//! Typed per-collection control-plane write client.
//!
//! The client is DID-parameterized: every statement carries the optional
//! `identity::Did` as the DefraDB ACP actor; authorization remains at the node.
//! Embedded paths default to the node DID and signer; HTTP paths authenticate
//! as the [`GraphqlEndpoint`]'s DID with a DefraDB bearer; anonymous HTTP
//! access is subject to DefraDB's native authorization.
//!
//! Write conventions (load-bearing — see `AGENTS.md`):
//! - every interpolated value goes through
//!   [`crate::graphql::escape_graphql_string`];
//! - list fields never render `[]` (typed as `JsonArray`, corrupts nillable
//!   array columns) — the shared field encoders emit `null` instead;
//! - `Option` fields omitted from an `update:` clause preserve the stored
//!   value; explicit clearing requires `field: null`.

#[cfg(feature = "embedded-node")]
use crate::node_scope::ContextCalls as _;

#[cfg(any(test, feature = "test-fixtures"))]
pub mod access_classification_fixture;
#[cfg(all(test, feature = "embedded-node"))]
mod agent_signer_conformance;
mod application_failure;
mod application_pairing;
#[cfg(feature = "embedded-node")]
pub mod assignment_receiver;
#[cfg(feature = "embedded-node")]
pub mod assignments;
pub mod authored_document;
pub mod body_verification;
mod client_agent_publication;
pub mod client_authentication;
mod client_pack_evidence;
pub mod client_request_input;
pub mod client_signed_agent;
pub mod client_signed_socket;
mod device_group;
pub use device_group::{AccountSigningError, DEVICE_NODE_RELATIONS};
#[cfg(feature = "embedded-node")]
pub mod placement_fence;
#[cfg(feature = "vera")]
pub(crate) use device_group::registration_evidence;
#[cfg(all(any(test, feature = "test-fixtures"), feature = "vera"))]
pub use device_group::signed_registration;
#[cfg(feature = "embedded-node")]
pub use device_group::verified_publisher_node;
#[cfg(feature = "embedded-node")]
pub(crate) mod transport_replica;
#[cfg(feature = "embedded-node")]
pub use device_group::DeviceGroupReadError;
pub mod account_recovery;
pub mod runtime_access;
pub mod runtime_endpoints;
pub mod runtime_route;
pub use client_pack_evidence::{
    prepare_pack_evidence, prepare_pack_evidence_from_history, prepare_pack_evidence_in_txn,
    prepare_pack_relationship, prepare_pack_schema_approval, verify_pack_schema_approval,
    PackApprovalScope, PackEvidence, PackEvidenceError, PackMutation, PackRelationship,
    PackRelationshipEvidence, PackRelationshipTarget, PackSchemaEvidence,
};
pub use runtime_route::{post_runtime_json, RuntimeRouteError};
mod pack_difference;
pub use client_request_input::{client_request_input, ClientRequestInputError};
pub use client_signed_agent::prepare_request_evidence;
pub use client_signed_agent::ClientSigningCapability;
pub use client_signed_agent::{
    configuration_replacement_patch, prepare_goal_delete_evidence, verify_goal_delete_evidence,
    verify_request_evidence, AuthoredSchemaIncompatibility, ValidatedSigningVersion,
};
pub use pack_difference::{
    PackMutationDifference, PackMutationKind, ValueShape, MAX_REPORTED_DIFFERENCES,
};
pub mod agent_session;
#[cfg(all(test, feature = "embedded-node"))]
mod client_signed_agent_conformance;
mod common;
pub mod decision_read;
mod delegation;
#[cfg(test)]
mod delegation_conformance;
mod destructive_decision;
#[cfg(feature = "embedded-node")]
pub mod document_decide;
#[cfg(feature = "embedded-node")]
mod document_policy;
#[cfg(all(test, feature = "embedded-node"))]
mod dormant_file_request_conformance;
mod error;
#[cfg(all(test, feature = "embedded-node"))]
mod event_policy_conformance;
mod graphql;
mod held_audience;
mod home_provider;
pub mod home_status;
pub mod host_grant;
#[cfg(all(test, feature = "embedded-node"))]
mod isolation_premise_tests;
#[cfg(feature = "embedded-node")]
pub mod node_deferred_operation;
mod node_document_publication;
mod node_permissions;
#[cfg(feature = "embedded-node")]
pub use node_permissions::holds_node_read;
pub mod node_readiness;
pub mod owed;
#[cfg(test)]
mod owed_conformance;
#[cfg(feature = "embedded-node")]
mod owed_delivery;
mod owner_staged_route;
mod pack_effect;
mod pairing_reader;
#[cfg(test)]
mod query_tests;
mod relationship_fence;
mod relationships;
mod retry;

pub const TRANSACT_CONFLICT_MAX_RETRIES: u32 = 3;
mod schema_contract;
#[cfg(feature = "embedded-node")]
pub mod schema_gate;
mod schema_install;
pub mod schema_introspection;
#[cfg(feature = "embedded-node")]
mod schema_management;
mod schema_view;
mod self_config_permission;
pub mod session_children;
mod stored_create;
mod subscription;
pub mod transport_publication;
#[cfg(feature = "embedded-node")]
pub mod transport_sentinel;
mod txn;
pub mod user_write;
#[cfg(test)]
mod user_write_conformance;
pub use acp::nac::NodePermission;
pub use pack_effect::{PackApprovalError, PackEffectApprover, PackReplayTransport};
pub use subscription::{GraphqlSubscription, SubscriptionEnd, SUBSCRIPTION_RENEWAL_PERIOD};
pub use txn::configuration_admission;
#[cfg(feature = "embedded-node")]
pub use txn::configuration_rows::ConfigurationRows;
#[cfg(feature = "embedded-node")]
pub use txn::reconcile_tool_permissions_as_node;
pub use txn::TRACING_TARGET as TXN_TRACING_TARGET;
pub use txn::{
    ActorRelationship, ResourceRelationship, VerifiedPackTransactionError, VerifiedPackTxn,
};
pub mod write_telemetry;

pub fn is_transaction_step_unavailable<E>(error: &E) -> bool
where
    E: TransactionFailure + ?Sized,
{
    retry::classified_transaction_conflict(error).is_some()
        || retry::is_transaction_storage_failure(error)
}

/// Whether `error` is a typed DefraDB transaction conflict, after every
/// attempt the transaction owner allowed.
pub fn is_classified_transaction_conflict<E>(error: &E) -> bool
where
    E: TransactionFailure + ?Sized,
{
    retry::classified_transaction_conflict(error).is_some()
}

/// Whether `error` carries a permanent database write rejection (unique-index
/// violation, invalid GraphQL request, or document constraint failure) rather
/// than a transport, credential, or storage failure.
pub fn is_permanent_write_rejection_error(error: &(dyn std::error::Error + 'static)) -> bool {
    access_error(error).is_some_and(ConfigClientError::is_permanent_write_rejection)
}

/// The store's account of the race a conflict lost; it names the access and the winning
/// write, never the collection or document.
pub fn classified_conflict_detail<E>(error: &E) -> Option<&str>
where
    E: TransactionFailure + ?Sized,
{
    error.config_client_error()?.conflict_detail()
}

/// For a typed DefraDB transaction conflict that outlasted the transaction
/// owner's attempts, whether a client may repeat the failed operation (Lean
/// `TransactionReplay.clientMayRepeat`); `None` when `error` is no conflict.
pub fn classified_conflict_repeatable<E>(error: &E) -> Option<bool>
where
    E: TransactionFailure + ?Sized,
{
    error.config_client_error()?.conflict_repeatable()
}

#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub fn classified_conflict_for_test() -> ConfigClientError {
    retry::transaction_conflict(write_telemetry::ConflictSource::StructuredCode)
}

#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub fn unconfirmed_commit_conflict_for_test() -> ConfigClientError {
    let mut error = classified_conflict_for_test();
    error.mark_unconfirmed_commit();
    error
}

#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub fn transient_store_failure_for_test(class: StoreTransientClass) -> ConfigClientError {
    match class {
        StoreTransientClass::TransientUncommitted => {
            txn::abandoned_operation_for_test(ConfigClientError::PoisonedByAbandonedOperation)
        }
        StoreTransientClass::TransientUnknownOutcome => {
            txn::abandoned_operation_for_test(ConfigClientError::ExecuteCallerTimeout)
        }
        StoreTransientClass::NotTransient => ConfigClientError::OwnerEndedBeforeRegistration,
    }
}

pub use authored_document::{
    create_authored_document, AuthoredDocumentCreateError, DocumentSchemaSource,
};
pub use client_agent_publication::{
    recovery_disposition, AgentPublicationObserver, ClientAgentJournal, HostReading,
    PublicationStage, PublicationStatus, RecoveryDisposition,
};
pub use common::{mint_recreate_identity, mint_recreate_identity_timestamp};
#[cfg(feature = "embedded-node")]
pub use node_deferred_operation::recover_deferred_node_operations;
#[cfg(feature = "embedded-node")]
pub use node_deferred_operation::{
    maybe_link_deferred_operation_in_txn, require_node_update_in_txn, DeferredOperationError,
};
pub use node_document_publication::publish_node_managers_in_txn;
#[cfg(feature = "embedded-node")]
pub use owner_staged_route::{consume_signed_command_nonce, OwnerStagedRoute};
pub use owner_staged_route::{SignedCommandNonceError, NONCE_RETENTION_SECONDS};
pub use pairing_reader::{PairingObservation, PairingReadReason};
pub use schema_contract::collection_schema_contract_digest;
pub use schema_contract::{SchemaContractError, SchemaFieldDelta};
pub use schema_install::{
    apply_client_schema_install, apply_schema_install, preview_client_schema_install,
    preview_schema_install, schema_install_decision, schema_install_mismatch,
    schema_install_refusal, schema_request_admitted, SchemaInstallError, SchemaInstallMismatch,
    SchemaInstallPlan,
};
pub use schema_view::{
    view_change_refusal, view_refusal, view_source_refusal, ReachedCollection, SchemaViewError,
    SchemaViewRefusal, SchemaViewRefused, ViewSource, ViewStorage,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use txn::NativeOperationObservation;
pub(crate) use txn::ReadAccess;
pub use txn::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT;
pub use txn::{
    actor_admitted, check_runtime_actor_authority, ensure_access_for_runtime_path,
    is_runtime_actor_authority_error, required_authority, ActingPrincipal, CallbackAgentSelection,
    ConfigApplyTxn, ConfigCursor, EventCursorSeedOutcome, IdempotentTransactionRetry,
    NativeOperationAbandoned, OwnedRows, OwnedRowsQuery, ReceiptWriteError, ReentrantEmbeddedWrite,
    RequiredAuthority, RuntimeActorAuthorityError, RuntimeHopCapError, RuntimePath,
    TransactionFinalityError,
};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use txn::{arm_node_operation_commit_timeout, NodeOperationFaultHandle};
#[cfg(feature = "embedded-node")]
pub use txn::{classify_acting_principal, ensure_runtime_path_actor, LocalConfigAccess};
#[cfg(any(test, feature = "test-fixtures"))]
pub use txn::{count_statements, StatementCounts};
#[cfg(any(test, feature = "test-fixtures"))]
pub use txn::{RelationshipChange, RelationshipChangeKind, RelationshipMatch};

#[cfg(feature = "http-server")]
pub(crate) use delegation::mint_beside_node;
#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub use delegation::{mint_expired_for_test, mint_with_lifetime_for_test};
pub use delegation::{
    DelegationError, RequestBoundAudience, VERA_DELEGATION_LIFETIME, VERA_REQUEST_BOUND_LIFETIME,
};
pub use destructive_decision::{DestructiveAuthority, DestructiveRefusal, InventoryRead};
pub use error::{
    ConfigClientError, RerunNote, RerunRequest, StoreTransientClass, TransactionConflict,
};
pub use held_audience::ResolveAudience;
pub use relationship_fence::{decide_grant, CompletionDecision, GrantOrigin};
pub use relationships::ConfigRelationshipGrant;
pub(crate) use retry::access_owner;
pub use retry::{
    deleted_document_id_in, is_permission_denied_in, is_transient_store_failure_in,
    transient_store_class_in, TransactionFailure,
};

/// The DefraDB access failure an erased error carries, if any. Callers that
/// must classify a failure without downcasting ask this instead of naming a
/// store type.
pub fn access_error<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a ConfigClientError> {
    gents_protocol::error_chain::find_map_source(error, access_owner)
}
pub use self_config_permission::{AgentSelfConfigPermission, AgentSelfConfigPermissionError};
pub use stored_create::StoredCreateCommands;
pub use write_telemetry::WriteTelemetryError;

use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(feature = "embedded-node")]
use defra_node::Node;
use futures::future::BoxFuture;
use gents_protocol::graphql::GraphqlRequestOptions;
use serde_json::Value;

type Result<T, E = ConfigClientError> = std::result::Result<T, E>;

pub(crate) enum WriteRoute<'a> {
    Http(&'a GraphqlEndpoint),
    #[cfg(feature = "embedded-node")]
    Local(&'a LocalConfigAccess),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphqlEndpoint {
    url: String,
    principal_did: Option<String>,
    client_authentication: Arc<runtime_endpoints::EndpointAuthentication>,
    delegated_authorization: Option<net::http::header::HeaderValue>,
    client_signed_agent_creates: bool,
    client_signing_capability: Option<ClientSigningCapability>,
    delegation_audience: held_audience::HeldAudienceCell,
    pack_replay: Option<pack_effect::PackReplayHandle>,
    extensions: crate::node_extension::Extensions,
    /// What this endpoint learned from its answers and the bearer it holds,
    /// shared by its clones. One cell, because `ConfigAccess` holds an
    /// endpoint inline.
    memory: EndpointMemory,
}

/// What an endpoint learned and holds: what its answers said of gzip request
/// bodies (Lean `RequestEncoding`), how long a bearer it mints lives, and the
/// bearer it last minted for a request. None of it is part of which endpoint
/// this is, so two endpoints compare equal whatever they hold.
#[derive(Clone, Default)]
struct EndpointMemory(Arc<Memory>);

struct CachedBearer {
    minted_instant: std::time::Instant,
    minted_wall: std::time::SystemTime,
    token: String,
}

struct Memory {
    request_encoding: gents_protocol::graphql::RequestEncoding,
    /// In seconds. A subscription is renewed at half of it and the runtime
    /// ends it at its expiry.
    bearer_lifetime_secs: u32,
    /// A request bearer and when it was minted on both clocks. Minting derives
    /// a public key and signs a token, both elliptic-curve work, and a client
    /// makes about a request a second, so a bearer is reused until half its
    /// lifetime has passed on both monotonic and wall clocks: macOS `Instant`
    /// (`mach_absolute_time`) freezes across system sleep while DefraDB checks
    /// JWT `exp` against `SystemTime::now()`, and backward wall-clock jumps
    /// also invalidate the cache. DefraDB bearers carry no nonce, so a captured
    /// one is usable for its whole lifetime either way.
    bearer: std::sync::Mutex<Option<CachedBearer>>,
}

impl Default for Memory {
    fn default() -> Self {
        Self::with_bearer_lifetime_secs(crate::identity::DEFRADB_BEARER_LIFETIME.as_secs() as u32)
    }
}

impl Memory {
    fn with_bearer_lifetime_secs(bearer_lifetime_secs: u32) -> Self {
        Self {
            request_encoding: gents_protocol::graphql::RequestEncoding::default(),
            bearer_lifetime_secs,
            bearer: std::sync::Mutex::new(None),
        }
    }
}

impl EndpointMemory {
    /// A fresh memory whose bearers live `bearer_lifetime_secs`: nothing
    /// learned and no bearer held.
    fn starting_over(bearer_lifetime_secs: u32) -> Self {
        Self(Arc::new(Memory::with_bearer_lifetime_secs(
            bearer_lifetime_secs,
        )))
    }

    fn request_encoding(&self) -> &gents_protocol::graphql::RequestEncoding {
        &self.0.request_encoding
    }

    fn bearer_lifetime(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.0.bearer_lifetime_secs))
    }

    fn forget_bearer(&self) {
        self.0
            .bearer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    fn reuse_or_mint(&self, mint: impl FnOnce() -> Result<String>) -> Result<String> {
        self.reuse_or_mint_at(
            std::time::Instant::now(),
            std::time::SystemTime::now(),
            mint,
        )
    }

    fn reuse_or_mint_at(
        &self,
        now_instant: std::time::Instant,
        now_wall: std::time::SystemTime,
        mint: impl FnOnce() -> Result<String>,
    ) -> Result<String> {
        let mut held = self
            .0
            .bearer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let half = self.bearer_lifetime() / 2;
        if let Some(cached) = held.as_ref() {
            let monotonic_fresh = now_instant
                .checked_duration_since(cached.minted_instant)
                .is_some_and(|elapsed| elapsed < half);
            let wall_fresh = now_wall
                .duration_since(cached.minted_wall)
                .is_ok_and(|elapsed| elapsed < half);
            if monotonic_fresh && wall_fresh {
                return Ok(cached.token.clone());
            }
        }
        let bearer = mint()?;
        *held = Some(CachedBearer {
            minted_instant: now_instant,
            minted_wall: now_wall,
            token: bearer.clone(),
        });
        Ok(bearer)
    }
}

impl std::fmt::Debug for EndpointMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointMemory")
            .field("bearer_lifetime_secs", &self.0.bearer_lifetime_secs)
            .finish_non_exhaustive()
    }
}

impl PartialEq for EndpointMemory {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for EndpointMemory {}

impl GraphqlEndpoint {
    pub fn anonymous(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            principal_did: None,
            client_authentication: Arc::new(runtime_endpoints::EndpointAuthentication::Fixed(
                gents_protocol::client_authentication::ClientAuthentication::Local,
            )),
            delegated_authorization: None,
            client_signed_agent_creates: false,
            client_signing_capability: None,
            delegation_audience: held_audience::HeldAudienceCell::default(),
            pack_replay: None,
            extensions: crate::node_extension::Extensions::default(),
            memory: EndpointMemory::default(),
        }
    }

    pub fn principal_did(&self) -> Option<&str> {
        self.principal_did.as_deref()
    }

    pub fn as_principal(url: impl Into<String>, principal_did: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            principal_did: Some(principal_did.into()),
            client_authentication: Arc::new(runtime_endpoints::EndpointAuthentication::Fixed(
                gents_protocol::client_authentication::ClientAuthentication::Local,
            )),
            delegated_authorization: None,
            client_signed_agent_creates: false,
            client_signing_capability: None,
            delegation_audience: held_audience::HeldAudienceCell::default(),
            pack_replay: None,
            extensions: crate::node_extension::Extensions::default(),
            memory: EndpointMemory::default(),
        }
    }

    /// Forward a caller's DefraDB bearer without minting a runtime node credential.
    pub fn with_delegated_authorization(
        url: impl Into<String>,
        authorization: &str,
    ) -> Result<Self, ConfigClientError> {
        if !(authorization.starts_with("Bearer ") && authorization.len() > 7) {
            return Err(ConfigClientError::BearerRequired);
        }
        let mut header = net::http::header::HeaderValue::from_str(authorization)
            .map_err(ConfigClientError::AuthorizationHeader)?;
        header.set_sensitive(true);
        Ok(Self {
            url: url.into(),
            principal_did: None,
            client_authentication: Arc::new(runtime_endpoints::EndpointAuthentication::Fixed(
                gents_protocol::client_authentication::ClientAuthentication::Local,
            )),
            delegated_authorization: Some(header),
            client_signed_agent_creates: false,
            client_signing_capability: None,
            delegation_audience: held_audience::HeldAudienceCell::default(),
            pack_replay: None,
            extensions: crate::node_extension::Extensions::default(),
            memory: EndpointMemory::default(),
        })
    }

    /// Preserve an HTTP caller's verified identity and original bearer. The caller
    /// must obtain `actor` from DefraDB's authenticated request extractor; this method
    /// neither verifies credentials nor mints a replacement signature.
    pub fn with_authenticated_delegation(
        url: impl Into<String>,
        authorization: &str,
        actor: identity::Did,
    ) -> Result<Self, ConfigClientError> {
        let mut endpoint = Self::with_delegated_authorization(url, authorization)?;
        endpoint.principal_did = Some(actor.to_string());
        Ok(endpoint)
    }

    /// **Must end with `/graphql`**: begin/commit/discard derive the REST base by stripping this suffix.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The genesis identifier from this endpoint's held delegation audience,
    /// if one was reported.
    pub fn held_genesis_id(&self) -> Option<String> {
        self.delegation_audience
            .record()
            .audience
            .and_then(|audience| audience.genesis_id)
    }

    /// Mint this endpoint's bearers with `lifetime`; a subscription is then
    /// renewed every half of it. A test reaches a renewal or an expiry in
    /// seconds this way instead of the default minute.
    /// Whole seconds; at least one.
    pub fn with_bearer_lifetime(mut self, lifetime: std::time::Duration) -> Self {
        self.memory = EndpointMemory::starting_over(
            u32::try_from(lifetime.as_secs()).unwrap_or(u32::MAX).max(1),
        );
        self
    }

    fn bearer_lifetime(&self) -> std::time::Duration {
        self.memory.bearer_lifetime()
    }

    /// How long a subscription authorized by this endpoint's own bearer is
    /// kept before it re-authenticates: half the bearer lifetime.
    pub fn subscription_renewal_period(&self) -> std::time::Duration {
        self.bearer_lifetime() / 2
    }

    /// Require the client principal to sign Agent, AgentContext and Tools
    /// genesis blocks and supported configuration updates locally.
    pub fn with_client_signed_agent_creates(mut self) -> Self {
        self.client_signed_agent_creates = true;
        self
    }

    /// Bind an explicitly held client key to this endpoint's authenticated actor.
    pub fn with_client_signing_capability(
        mut self,
        capability: ClientSigningCapability,
    ) -> Result<Self> {
        if self.delegated_authorization.is_some()
            || self.principal_did.as_deref() != Some(capability.did())
        {
            return Err(ConfigClientError::ClientSignerMismatch);
        }
        self.client_signing_capability = Some(capability);
        self.memory = EndpointMemory::starting_over(self.memory.0.bearer_lifetime_secs);
        Ok(self)
    }

    /// Return only the explicitly held key bound to this client actor.
    pub fn held_client_signing_capability(&self) -> Result<&ClientSigningCapability> {
        let capability = self
            .client_signing_capability
            .as_ref()
            .ok_or(ConfigClientError::ClientAgentSignerRequired)?;
        if self.delegated_authorization.is_some()
            || self.principal_did.as_deref() != Some(capability.did())
        {
            return Err(ConfigClientError::ClientSignerMismatch);
        }
        Ok(capability)
    }

    /// Hold the delegation audience the endpoint's node reported in its
    /// status, so that a held key mints a Vera delegation for it; a node that
    /// reports none keeps the identity token
    /// (`Identity.UserDelegation.resolve`). An endpoint is resolved when it
    /// is built and again after its node refuses its credential.
    pub fn with_reported_delegation_audience(
        mut self,
        reported: gents_protocol::delegation_audience::ReportedDelegationAudience,
    ) -> Result<Self> {
        use gents_protocol::delegation_audience::ReportedDelegationAudience as Reported;
        self.delegation_audience = held_audience::HeldAudienceCell::new(match reported {
            Reported::Absent => None,
            Reported::Named(audience) => Some(audience),
            Reported::Unavailable => return Err(DelegationError::AudienceUnavailable.into()),
        });
        Ok(self)
    }

    /// Bind the existing client actor to one runtime-hosted pack interpreter.
    pub fn with_pack_replay(mut self, replay: Arc<dyn PackReplayTransport>) -> Result<Self> {
        self.held_client_signing_capability()?;
        self.pack_replay = Some(pack_effect::PackReplayHandle(replay));
        self.client_signed_agent_creates = true;
        Ok(self)
    }

    pub fn with_extension<T>(
        mut self,
        value: Arc<T>,
    ) -> std::result::Result<Self, crate::node_extension::ExtensionError>
    where
        T: std::any::Any + Send + Sync,
    {
        self.extensions.attach(value)?;
        Ok(self)
    }

    pub fn with_extensions(
        mut self,
        extensions: &crate::node_extension::Extensions,
    ) -> std::result::Result<Self, crate::node_extension::ExtensionError> {
        self.extensions.attach_all(extensions)?;
        Ok(self)
    }

    pub fn extension<T>(&self) -> Option<Arc<T>>
    where
        T: std::any::Any + Send + Sync,
    {
        self.extensions.get::<T>()
    }

    pub(crate) fn replays_pack(&self) -> bool {
        self.pack_replay.is_some()
    }

    pub fn is_anonymous(&self) -> bool {
        self.principal_did.is_none() && self.delegated_authorization.is_none()
    }

    /// The endpoint authority a request to it carries in `Host`: DefraDB's
    /// token audience, with the port only when it is not the scheme default.
    pub(crate) fn audience(&self) -> Result<String> {
        let url = url::Url::parse(self.url.trim()).map_err(|source| {
            ConfigClientError::ParseEndpoint {
                url: self.url.clone(),
                source,
            }
        })?;
        let host = url
            .host_str()
            .ok_or_else(|| ConfigClientError::EndpointHost {
                url: self.url.clone(),
            })?;
        Ok(match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        })
    }

    /// Whether the runtime behind this endpoint decides document access
    /// through an external provider, as its status reported.
    pub fn reports_external_provider(&self) -> bool {
        self.delegation_audience.has_audience()
    }

    pub(crate) fn is_vera_backend(&self) -> bool {
        self.delegation_audience.has_audience()
            || self
                .extensions
                .get::<crate::local::document_acp::BoundPolicyIds>()
                .is_some_and(|bound| {
                    bound.ids() != gents_protocol::schemas::HomePolicyIds::node_store()
                })
    }

    /// Whether `authorization` mints a Vera delegation, which lapses within
    /// minutes, rather than forwarding a bearer or minting an identity token.
    pub fn mints_delegations(&self) -> bool {
        self.delegated_authorization.is_none()
            && self.client_signing_capability.is_some()
            && self.delegation_audience.has_audience()
    }

    pub fn authorization(&self) -> Result<Option<String>> {
        self.authorization_for(&self.delegation_audience.record())
    }

    fn authorization_for(
        &self,
        record: &gents_protocol::delegation_audience::HeldRecord,
    ) -> Result<Option<String>> {
        if let Some(value) = &self.delegated_authorization {
            return Ok(Some(value.to_str()?.to_owned()));
        }
        let Some(did) = self.principal_did.as_deref() else {
            return Ok(None);
        };
        let Some(capability) = &self.client_signing_capability else {
            return Err(ConfigClientError::ClientAgentSignerRequired);
        };
        let authorization = match &record.audience {
            Some(node) => format!(
                "Bearer {}",
                delegation::mint(
                    capability,
                    node,
                    record.clock.as_ref(),
                    self.delegation_audience.device_now()
                )?
            ),
            None => {
                let audience = self.audience()?;
                self.memory.reuse_or_mint(|| {
                    Ok(crate::identity::mint_defradb_bearer(
                        did,
                        &audience,
                        &capability.config,
                        self.bearer_lifetime(),
                    )?)
                })?
            }
        };
        Ok(Some(authorization))
    }

    /// Authorize a subscription handshake. A minted identity bearer is fresh
    /// for each handshake, never reused, so the renewal falls half a lifetime
    /// before the runtime ends the stream at the bearer's expiry; delegated and
    /// delegation credentials are as for any request.
    pub(crate) fn authorize_subscription(
        &self,
        request: net::http::RequestBuilder,
    ) -> Result<net::http::RequestBuilder> {
        let minted = match (&self.principal_did, &self.client_signing_capability) {
            (Some(did), Some(capability))
                if self.delegated_authorization.is_none()
                    && self.delegation_audience.record().audience.is_none() =>
            {
                Some(crate::identity::mint_defradb_bearer(
                    did,
                    &self.audience()?,
                    &capability.config,
                    self.bearer_lifetime(),
                )?)
            }
            _ => None,
        };
        let value = match minted {
            Some(authorization) => {
                let mut value = net::http::header::HeaderValue::from_str(&authorization)
                    .map_err(ConfigClientError::BearerHeader)?;
                value.set_sensitive(true);
                Some(value)
            }
            None => self.authorization_header()?,
        };
        Ok(match value {
            Some(value) => request.header(net::http::header::AUTHORIZATION, value),
            None => request,
        })
    }

    fn authorization_header(&self) -> Result<Option<net::http::header::HeaderValue>> {
        let Some(authorization) = self.authorization()? else {
            return Ok(None);
        };
        let mut value = net::http::header::HeaderValue::from_str(&authorization)
            .map_err(ConfigClientError::BearerHeader)?;
        value.set_sensitive(true);
        Ok(Some(value))
    }

    /// Authorize a request inside the transaction `id`. Its transaction
    /// recovers a refusal of its credential as a unit
    /// (`Identity.HeldAudience.resendUnit`), never the request alone.
    pub(crate) fn authorize_in_transaction(
        &self,
        request: net::http::RequestBuilder,
        id: &str,
    ) -> Result<net::http::RequestBuilder> {
        Ok(self.authorize(request)?.header("x-defradb-tx", id))
    }

    pub fn authorize(
        &self,
        request: net::http::RequestBuilder,
    ) -> Result<net::http::RequestBuilder> {
        Ok(match self.authorization_header()? {
            Some(value) => request.header(net::http::header::AUTHORIZATION, value),
            None => request,
        })
    }
}

/// Serialized as its URL: the acting DID is an access decision, not output.
impl serde::Serialize for GraphqlEndpoint {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.url)
    }
}

impl std::fmt::Display for GraphqlEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url)
    }
}

#[derive(Clone)]
pub enum ConfigAccess {
    Graphql(GraphqlEndpoint),
    #[cfg(feature = "embedded-node")]
    Local(Box<LocalConfigAccess>),
}

/// Reads use the existing owner; adapters add no retry or authorization decision.
#[async_trait::async_trait]
pub trait ConfigRead: Send + Sync {
    async fn execute_read(&self, document: &str) -> Result<Value>;

    fn reader_did(&self) -> Option<String> {
        None
    }

    async fn execute_read_with_variables(
        &self,
        _document: &str,
        _variables: &Value,
    ) -> Result<Value> {
        Err(ConfigClientError::ReadVariablesUnsupported)
    }

    /// Configuration rows of `node_did`, admitted as
    /// [`ConfigApplyTxn::execute_configuration`] admits them.
    async fn execute_configuration_read(
        &self,
        _node_did: &str,
        _document: &str,
        _collections: &[&str],
    ) -> Result<Value> {
        Err(ConfigClientError::ConfigurationReadUnsupported)
    }

    async fn collection_version(&self, _collection: &str) -> Result<Option<Value>> {
        Ok(None)
    }
}

#[async_trait::async_trait]
impl ConfigRead for ConfigAccess {
    async fn collection_version(&self, collection: &str) -> Result<Option<Value>> {
        Self::collection_version(self, collection).await
    }

    async fn execute_configuration_read(
        &self,
        node_did: &str,
        document: &str,
        collections: &[&str],
    ) -> Result<Value> {
        self.execute_configuration(node_did, document, collections)
            .await
    }

    async fn execute_read(&self, document: &str) -> Result<Value> {
        self.execute(document).await
    }

    fn reader_did(&self) -> Option<String> {
        self.actor_did()
    }

    async fn execute_read_with_variables(
        &self,
        document: &str,
        variables: &Value,
    ) -> Result<Value> {
        self.execute_with_variables(document, variables).await
    }
}

#[async_trait::async_trait]
impl ConfigRead for ConfigApplyTxn<'_> {
    async fn collection_version(&self, collection: &str) -> Result<Option<Value>> {
        Self::collection_version(self, collection).await
    }

    async fn execute_configuration_read(
        &self,
        node_did: &str,
        document: &str,
        collections: &[&str],
    ) -> Result<Value> {
        self.execute_configuration(node_did, document, collections)
            .await
    }

    async fn execute_read(&self, document: &str) -> Result<Value> {
        graphql::ensure_query_document(document)?;
        self.execute(document).await
    }

    fn reader_did(&self) -> Option<String> {
        self.actor_did().map(str::to_owned)
    }

    async fn execute_read_with_variables(
        &self,
        document: &str,
        variables: &Value,
    ) -> Result<Value> {
        graphql::ensure_query_document(document)?;
        self.execute_with_variables(document, variables).await
    }
}

impl ConfigAccess {
    pub fn graphql(url: impl Into<String>) -> Self {
        Self::Graphql(GraphqlEndpoint::anonymous(url))
    }

    pub fn graphql_as(url: impl Into<String>, principal_did: impl Into<String>) -> Self {
        Self::Graphql(GraphqlEndpoint::as_principal(url, principal_did))
    }

    #[cfg(feature = "embedded-node")]
    pub fn local(node: Arc<Node>) -> Self {
        Self::Local(Box::new(LocalConfigAccess::new(node)))
    }

    /// Bind document reads and writes to this actor across retries and transactions.
    /// A denied operation retains this identity; it never retries as the node.
    #[cfg(feature = "embedded-node")]
    pub fn local_as(node: Arc<Node>, identity: identity::Did) -> Self {
        Self::Local(Box::new(
            LocalConfigAccess::new(node).with_identity(identity),
        ))
    }

    /// Reads as the Node `node` serves: what it configures is its own key's to
    /// read, and an anonymous read finds no document that has an owner.
    #[cfg(feature = "embedded-node")]
    pub fn local_as_served_node(node: &Arc<Node>) -> Result<Self> {
        let Some(did) = node.node_identity_did() else {
            return Ok(Self::local(Arc::clone(node)));
        };
        let did = identity::Did::new(did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        Ok(Self::local_as(Arc::clone(node), did))
    }

    /// Carry the Vera delegation the direct request this access serves
    /// presented, for the writes it makes in this process as its User
    /// (`Identity.UserDelegation.admitPresented`); a non-local access is
    /// unchanged.
    pub fn with_presented_delegation(
        self,
        presented: Option<user_write::PresentedDelegation>,
    ) -> Self {
        match (self, presented) {
            #[cfg(feature = "embedded-node")]
            (Self::Local(local), Some(presented)) => {
                Self::Local(Box::new(local.with_presented_delegation(presented)))
            }
            (access, _) => access,
        }
    }

    /// The runtime host's own access as its node: it holds the runtime key,
    /// so it carries the key's proof (`Identity.OwnerStaged.KeyCarrier.hostAccess`).
    #[cfg(feature = "embedded-node")]
    pub fn local_runtime(
        node: Arc<Node>,
        runtime: Arc<dyn crate::identity::NodeIdentity>,
    ) -> Result<Self> {
        let actor = identity::Did::new(runtime.did())
            .map_err(ConfigClientError::RelationshipTargetIdentity)?;
        let access = Self::local_as(node, actor);
        Ok(access.with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(runtime)))
    }

    #[cfg(feature = "embedded-node")]
    pub fn local_managed_agent(
        node: Arc<Node>,
        actor: identity::Did,
        identity: &dyn crate::identity::NodeIdentity,
    ) -> Result<Self> {
        let signer = identity
            .managed_agent_signer()
            .ok_or(ConfigClientError::ManagedAgentSignerRequired)?;
        if actor.as_str() != identity.did() {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        Self::local_with_agent_signer(node, actor, signer)
    }

    #[cfg(feature = "embedded-node")]
    pub fn local_with_agent_signer(
        node: Arc<Node>,
        actor: identity::Did,
        signer: crate::identity::ManagedAgentSigner,
    ) -> Result<Self> {
        if actor.as_str() != signer.did() || node.node_identity_did() != Some(signer.node_did()) {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        let local = LocalConfigAccess::new(node)
            .with_identity(actor)
            .with_agent_signer(signer);
        Ok(Self::Local(Box::new(local)))
    }

    /// Hand this local access the runtime key's derivation proof, so the
    /// owner-staged decision may stage as an Agent the runtime controls
    /// (`Identity.OwnerStaged.derivedAgents`). A proof for another node's
    /// key is not attached.
    pub fn with_runtime_agent_proof(
        self,
        proof: Option<crate::identity::RuntimeAgentProof>,
    ) -> Self {
        let Some(proof) = proof else {
            return self;
        };
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(mut local) => {
                let proof_did = proof.runtime_did().to_owned();
                if !local.attach_agent_proof(proof) {
                    tracing::warn!(
                        proof_did,
                        node_did = local.node().node_identity_did(),
                        "runtime agent proof does not match the node; not attached"
                    );
                }
                Self::Local(local)
            }
            other => {
                let _ = proof;
                other
            }
        }
    }

    #[cfg(feature = "embedded-node")]
    pub fn local_with_optional_agent_signer(
        node: Arc<Node>,
        actor: identity::Did,
        signer: Option<crate::identity::ManagedAgentSigner>,
    ) -> Result<Self> {
        match signer {
            Some(signer) => Self::local_with_agent_signer(node, actor, signer),
            None => Ok(Self::local_as(node, actor)),
        }
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn has_managed_agent_signer(&self) -> bool {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local.has_agent_signer(),
            Self::Graphql(_) => false,
        }
    }

    #[cfg(all(test, feature = "embedded-node"))]
    fn check_local_mutation_signer(&self) -> Result<()> {
        match self {
            Self::Local(local) => local.require_mutation_signer(),
            Self::Graphql(_) => Err(ConfigClientError::EmbeddedAccessRequired),
        }
    }

    /// Returns the explicitly selected actor, without interpreting delegated
    /// bearer contents or substituting the runtime identity.
    pub fn actor_did(&self) -> Option<String> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local.identity().map(ToString::to_string),
            Self::Graphql(endpoint) => endpoint.principal_did.clone(),
        }
    }

    /// Preserve client signing intent when the selected transport is embedded.
    /// Embedded access whose client-signed writes travel through `endpoint`,
    /// the loopback HTTP endpoint of this same node held by the same actor.
    /// Reads stay on the embedded node as that actor.
    pub fn with_client_signed_writes_through(mut self, endpoint: GraphqlEndpoint) -> Result<Self> {
        #[cfg(feature = "embedded-node")]
        {
            let Self::Local(local) = &mut self else {
                return Err(ConfigClientError::EmbeddedAccessRequired);
            };
            let capability = endpoint.held_client_signing_capability()?;
            if local.identity().map(identity::Did::as_str) != Some(capability.did()) {
                return Err(ConfigClientError::ClientSignerMismatch);
            }
            local.route_client_signed_writes(endpoint);
            Ok(self)
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            let _ = (&mut self, endpoint);
            Err(ConfigClientError::EmbeddedAccessRequired)
        }
    }

    /// The transport a mutation takes from this access.
    pub(crate) fn write_route(&self) -> WriteRoute<'_> {
        match self {
            Self::Graphql(endpoint) => WriteRoute::Http(endpoint),
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local
                .client_endpoint()
                .map_or(WriteRoute::Local(local), WriteRoute::Http),
        }
    }

    /// The endpoint for an operation served by the runtime, including
    /// client-signed writes from an embedded access with a loopback route.
    pub fn runtime_write_endpoint(&self) -> Option<&GraphqlEndpoint> {
        match self.write_route() {
            WriteRoute::Http(endpoint) => Some(endpoint),
            #[cfg(feature = "embedded-node")]
            WriteRoute::Local(_) => None,
        }
    }

    /// The DID whose signing key this access's client holds: its endpoint's,
    /// or the endpoint an embedded access routes its client-signed writes
    /// through.
    pub fn client_held_signer_did(&self) -> Option<&str> {
        match self.write_route() {
            WriteRoute::Http(endpoint) => endpoint
                .held_client_signing_capability()
                .ok()
                .map(|capability| capability.did()),
            #[cfg(feature = "embedded-node")]
            WriteRoute::Local(_) => None,
        }
    }

    pub fn client_signer(&self) -> Result<ClientSigningCapability> {
        match self.write_route() {
            WriteRoute::Http(endpoint) => endpoint.held_client_signing_capability().cloned(),
            #[cfg(feature = "embedded-node")]
            WriteRoute::Local(_) => Err(ConfigClientError::ClientAgentSignerRequired),
        }
    }

    pub fn with_client_signed_configuration(mut self) -> Self {
        match &mut self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local.require_client_signed_writes(),
            Self::Graphql(endpoint) => endpoint.client_signed_agent_creates = true,
        }
        self
    }

    pub fn managed_agent_signer(&self) -> Option<crate::identity::ManagedAgentSigner> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local.agent_signer(),
            Self::Graphql(_) => None,
        }
    }

    /// See [`LocalConfigAccess::begin_store_release`].
    #[cfg(feature = "embedded-node")]
    pub fn begin_store_release(&self) -> Option<crate::local::home::StoreRelease> {
        match self {
            Self::Local(local) => local.begin_store_release(),
            Self::Graphql(_) => None,
        }
    }

    /// See [`LocalConfigAccess::release_store`].
    pub fn release_store(&self) {
        #[cfg(feature = "embedded-node")]
        if let Self::Local(local) = self {
            local.release_store();
        }
    }

    #[cfg(feature = "embedded-node")]
    pub fn claimed_local(node: Arc<Node>, claim: crate::local::home::StoreLock) -> Result<Self> {
        Ok(Self::Local(Box::new(LocalConfigAccess::claimed(
            node, claim,
        )?)))
    }

    #[cfg(feature = "embedded-node")]
    pub fn claimed_local_as(
        node: Arc<Node>,
        claim: crate::local::home::StoreLock,
        identity: identity::Did,
    ) -> Result<Self> {
        Ok(Self::Local(Box::new(
            LocalConfigAccess::claimed(node, claim)?.with_identity(identity),
        )))
    }

    #[cfg(feature = "embedded-node")]
    pub fn local_node(&self) -> Option<&Arc<Node>> {
        match self {
            Self::Local(local) => Some(local.node()),
            Self::Graphql(_) => None,
        }
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) async fn run_local_owned<T, E, F, Fut>(&self, operation: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<ConfigClientError> + Send + 'static,
        F: FnOnce(Arc<Node>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, E>> + Send + 'static,
    {
        match self {
            Self::Local(local) => local.run_owned(operation).await,
            Self::Graphql(_) => Err(ConfigClientError::LocalAccessRequired.into()),
        }
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Self::Graphql(_) => "graphql",
            #[cfg(feature = "embedded-node")]
            Self::Local(_) => "local",
        }
    }

    pub fn execute<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            #[cfg(any(test, feature = "test-fixtures"))]
            txn::record_statement(None, query);
            match self {
                Self::Graphql(graphql) => post_graphql(graphql, query).await,
                #[cfg(feature = "embedded-node")]
                Self::Local(local) => {
                    let response = Self::read_local_response_owned(
                        local,
                        query,
                        None,
                        "",
                        txn::ReadAccess::Partial,
                    )
                    .await?;
                    if response.has_errors() {
                        let operation = crate::acp_telemetry::graphql_operation_label(query);
                        crate::graphql::ensure_no_errors(&response, &operation)?;
                    }
                    Ok(crate::graphql::into_data_envelope(response.data))
                }
            }
        })
    }

    /// [`Self::execute`] with GraphQL variables for the document.
    pub fn execute_with_variables<'a>(
        &'a self,
        query: &'a str,
        variables: &'a Value,
    ) -> BoxFuture<'a, Result<Value>> {
        self.read_with_variables(query, variables, txn::ReadAccess::Partial)
    }

    fn read_with_variables<'a>(
        &'a self,
        query: &'a str,
        variables: &'a Value,
        access: txn::ReadAccess,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            #[cfg(any(test, feature = "test-fixtures"))]
            txn::record_statement(None, query);
            match self {
                Self::Graphql(graphql) => {
                    let _ = access;
                    post_graphql_with_variables(graphql, query, variables).await
                }
                #[cfg(feature = "embedded-node")]
                Self::Local(local) => {
                    let response =
                        Self::read_local_response_owned(local, query, Some(variables), "", access)
                            .await?;
                    if response.has_errors() {
                        let operation = crate::acp_telemetry::graphql_operation_label(query);
                        crate::graphql::ensure_no_errors(&response, &operation)?;
                    }
                    Ok(crate::graphql::into_data_envelope(response.data))
                }
            }
        })
    }

    /// A read a decision is taken on: the absence of a row it does not
    /// return is acted upon (a receipt to withdraw, an owed removal, a
    /// client access request). Embedded, it is a strict read, and an access
    /// check without an answer is [`ConfigClientError::DecisionReadUnanswered`]
    /// or [`ConfigClientError::DecisionReadFailed`]
    /// (`DecisionRead.decides_only_on_a_complete_read`). External premise:
    /// DefraDB's HTTP API has no strict read at this pin, so over HTTP it is
    /// [`Self::read`].
    pub fn read_for_decision<'a>(
        &'a self,
        operation: &'a gents_protocol::document_query::Rendered,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            decision_read::run_decided(|| {
                self.read_with_variables(
                    &operation.document,
                    &operation.variables,
                    txn::ReadAccess::Strict,
                )
            })
            .await
        })
    }

    /// Execute a rendered read and return its envelope.
    pub fn read<'a>(
        &'a self,
        operation: &'a gents_protocol::document_query::Rendered,
    ) -> BoxFuture<'a, Result<Value>> {
        self.execute_with_variables(&operation.document, &operation.variables)
    }

    /// Apply schema SDL; callers must perform their own structural compatibility check first.
    pub async fn add_collection(&self, sdl: &str) -> Result<()> {
        match self {
            Self::Graphql(graphql) => {
                let api_base = graphql_api_base(graphql.url())?;
                let url = format!("{api_base}/collections");
                let client = graphql::http_client().await?;
                let response = graphql
                    .send_resolving(|graphql| {
                        Ok(graphql
                            .authorize(client.post(&url))?
                            .header(net::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
                            .body(sdl.to_owned()))
                    })
                    .await?
                    .map_err(|source| ConfigClientError::PostSchema {
                        url: url.clone(),
                        source: Box::new(source),
                    })?;
                let status = response.status();
                let bytes = response.bytes().await.map_err(|source| {
                    ConfigClientError::ReadSchemaResponse {
                        url: url.clone(),
                        source: Box::new(source),
                    }
                })?;
                if !status.is_success() {
                    return Err(ConfigClientError::SchemaStatus {
                        url,
                        status,
                        body: String::from_utf8_lossy(&bytes).into_owned(),
                    });
                }
                Ok(())
            }
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => {
                let sdl = sdl.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        match context.identity() {
                            Some(_) => node.add_collection_as(&context, &sdl).await,
                            None => node.add_collection(&sdl).await,
                        }
                        .map(|_| ())
                        .map_err(|error| ConfigClientError::AddSchema(Box::new(error)))
                    })
                    .await
            }
        }
    }

    pub async fn collection_fields(&self, collection: &str) -> Result<Option<BTreeSet<String>>> {
        Ok(self.collection_version(collection).await?.map(|version| {
            version
                .get("Fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|field| field.get("Name").and_then(Value::as_str))
                .map(ToOwned::to_owned)
                .collect()
        }))
    }

    pub async fn collection_names(&self) -> Result<BTreeSet<String>> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) if local.identity().is_some() => Ok(self
                .collection_versions()
                .await?
                .into_iter()
                .filter(|version| version["IsActive"].as_bool().unwrap_or(true))
                .filter_map(|version| version["Name"].as_str().map(str::to_owned))
                .collect()),
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => Ok(local.node().list_collections()?.into_iter().collect()),
            Self::Graphql(graphql) => {
                let api_base = graphql_api_base(graphql.url())?;
                let url = format!("{api_base}/collections?get_inactive=true");
                let client = graphql::http_client().await?;
                let versions: Value = graphql
                    .send_resolving(|graphql| graphql.authorize(client.get(&url)))
                    .await?
                    .map_err(|source| ConfigClientError::FetchCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?
                    .error_for_status()
                    .map_err(|source| ConfigClientError::FetchCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?
                    .json()
                    .await
                    .map_err(|source| ConfigClientError::DecodeCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?;
                Ok(versions
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|version| {
                        version
                            .get("IsActive")
                            .and_then(Value::as_bool)
                            .unwrap_or(true)
                    })
                    .filter_map(|version| version.get("Name").and_then(Value::as_str))
                    .map(ToOwned::to_owned)
                    .collect())
            }
        }
    }

    pub(super) async fn schema_request(
        &self,
        method: net::http::Method,
        route: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        #[cfg(feature = "embedded-node")]
        let Self::Graphql(endpoint) = self
        else {
            return Err(ConfigClientError::SchemaEndpointRequired);
        };
        #[cfg(not(feature = "embedded-node"))]
        let Self::Graphql(endpoint) = self;
        let url = format!("{}/{}", graphql_api_base(endpoint.url())?, route);
        let client = graphql::http_client().await?;
        let response = endpoint
            .send_resolving(|endpoint| {
                let request = endpoint.authorize(client.request(method.clone(), &url))?;
                Ok(match &body {
                    Some(body) => request.json(body),
                    None => request,
                })
            })
            .await?
            .map_err(|source| ConfigClientError::SchemaOperation {
                url: url.clone(),
                source: Box::new(source),
            })?;
        schema_response(response).await
    }

    pub async fn collection_versions(&self) -> Result<Vec<Value>> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => {
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let versions = match context.identity() {
                            Some(_) => {
                                let selector = schema::CollectionSelector {
                                    get_inactive: true,
                                    ..Default::default()
                                };
                                node.get_collections_as(&context, &selector).await?
                            }
                            None => node.get_all_collection_versions().await?,
                        };
                        versions
                            .into_iter()
                            .map(|v| serde_json::to_value(v).map_err(Into::into))
                            .collect::<Result<_>>()
                    })
                    .await
            }
            Self::Graphql(_) => serde_json::from_value(
                self.schema_request(
                    net::http::Method::GET,
                    "collections?get_inactive=true",
                    None,
                )
                .await?,
            )
            .map_err(Into::into),
        }
    }

    pub async fn collection_version(&self, collection: &str) -> Result<Option<Value>> {
        crate::graphql::validate_collection_identifier(collection)?;
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) if local.identity().is_some() => {
                let collection = collection.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let selector = schema::CollectionSelector::with_names(vec![collection]);
                        node.get_collections_as(&context, &selector)
                            .await?
                            .into_iter()
                            .next()
                            .map(serde_json::to_value)
                            .transpose()
                            .map_err(ConfigClientError::SerializeCollectionVersion)
                    })
                    .await
            }
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => local
                .node()
                .get_collection(collection)?
                .map(serde_json::to_value)
                .transpose()
                .map_err(ConfigClientError::SerializeCollectionVersion),
            Self::Graphql(graphql) => {
                let api_base = graphql_api_base(graphql.url())?;
                let url = format!("{api_base}/collections?get_inactive=true");
                let client = graphql::http_client().await?;
                let versions: Value = graphql
                    .send_resolving(|graphql| graphql.authorize(client.get(&url)))
                    .await?
                    .map_err(|source| ConfigClientError::FetchCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?
                    .error_for_status()
                    .map_err(|source| ConfigClientError::FetchCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?
                    .json()
                    .await
                    .map_err(|source| ConfigClientError::DecodeCollectionVersions {
                        url: url.clone(),
                        source: Box::new(source),
                    })?;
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
}

#[derive(Debug, Clone)]
pub struct ExistingDocumentRef {
    pub doc_id: String,
    pub deleted: bool,
}

pub(super) async fn schema_response(response: net::http::Response) -> Result<Value> {
    let status = response.status();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        return Err(ConfigClientError::SchemaOperationStatus {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    if bytes.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_slice(&bytes)?)
    }
}

pub fn graphql_api_base(graphql: &str) -> Result<String, ConfigClientError> {
    graphql
        .trim()
        .strip_suffix("/graphql")
        .map(ToOwned::to_owned)
        .ok_or_else(|| ConfigClientError::GraphqlApiBase {
            graphql: graphql.to_owned(),
        })
}

fn is_probably_local_graphql_endpoint(graphql: &str) -> bool {
    let graphql = graphql.trim();
    graphql.contains("127.0.0.1") || graphql.contains("localhost")
}

/// What a person reads of a failed HTTP GraphQL query: an update of Gents when
/// the edge of a Vera home asked for a delegation this client cannot present
/// (`Identity.HeldAudience.told`), the server's GraphQL error alone when a live
/// runtime answered with execution errors, otherwise the failure and its
/// operator next steps (identity refusal or unreachable endpoint).
fn graphql_query_failure(graphql: &str, source: &ConfigClientError) -> String {
    if source.edge_requires_delegation() {
        crate::local::document_acp::DocumentAcpError::DelegationRequired.to_string()
    } else if source.refused_by_runtime() {
        format!("{source}\n{}", graphql_diagnostic_hint(graphql, true))
    } else if source.is_graphql_rejection() {
        source.to_string()
    } else {
        format!("{source}\n{}", graphql_diagnostic_hint(graphql, false))
    }
}

pub fn graphql_diagnostic_hint(graphql: &str, refused: bool) -> String {
    if refused {
        format!(
            "Next:\n  1. The runtime at {graphql} does not admit this identity; run the command from the home that runtime serves\n  2. Or have that home's owner admit this identity\n  3. If the runtime was updated more recently than this device, update Gents on this device"
        )
    } else if is_probably_local_graphql_endpoint(graphql) {
        "Next:\n  1. If this home is not initialized, run `gents init`\n  2. Start the runtime with `gents runtime server`\n  3. Inspect it with `gents status`".to_string()
    } else {
        format!(
            "Next:\n  1. Verify the GraphQL endpoint {graphql}\n  2. Retry with `--graphql {graphql}` or point the command at the correct runtime"
        )
    }
}

/// [`post_graphql`] with GraphQL variables for the document.
pub async fn post_graphql_with_variables(
    graphql: &GraphqlEndpoint,
    query: &str,
    variables: &Value,
) -> Result<Value> {
    graphql::query_with_options(
        graphql,
        query,
        Some(variables),
        GraphqlRequestOptions::default(),
    )
    .await
    .map_err(|error| ConfigClientError::HttpQuery {
        endpoint: graphql.url().to_owned(),
        source: Box::new(error),
    })
}

pub async fn post_graphql(graphql: &GraphqlEndpoint, query: &str) -> Result<Value> {
    query_graphql_with_options(graphql, query, GraphqlRequestOptions::default()).await
}

/// Execute one HTTP GraphQL read; mutations are rejected before network I/O.
pub async fn query_graphql_with_options(
    graphql: &GraphqlEndpoint,
    query: &str,
    options: GraphqlRequestOptions,
) -> Result<Value> {
    graphql::query_with_options(graphql, query, None, options)
        .await
        .map_err(|error| ConfigClientError::HttpQuery {
            endpoint: graphql.url().to_owned(),
            source: Box::new(error),
        })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant, SystemTime};

    use super::EndpointMemory;

    #[test]
    fn bearer_cache_invalidates_on_wall_clock_expiry_backward_jump_and_monotonic_expiry() {
        let memory = EndpointMemory::starting_over(60);
        let t0_instant = Instant::now();
        let t0_wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let minted_count = Cell::new(0usize);
        let next_token = || {
            let next = minted_count.get() + 1;
            minted_count.set(next);
            Ok(format!("bearer-{next}"))
        };

        let first = memory
            .reuse_or_mint_at(t0_instant, t0_wall, next_token)
            .expect("initial mint");
        assert_eq!(first, "bearer-1");
        assert_eq!(minted_count.get(), 1);

        let reused = memory
            .reuse_or_mint_at(
                t0_instant + Duration::from_secs(10),
                t0_wall + Duration::from_secs(10),
                next_token,
            )
            .expect("reuse within half lifetime");
        assert_eq!(reused, "bearer-1");
        assert_eq!(minted_count.get(), 1);

        // Simulated macOS sleep/wake: monotonic Instant barely advances while
        // wall-clock SystemTime advances past half-lifetime.
        let post_sleep_instant = t0_instant + Duration::from_millis(1);
        let post_sleep_wall = t0_wall + Duration::from_secs(30);
        let reminted_wall = memory
            .reuse_or_mint_at(post_sleep_instant, post_sleep_wall, next_token)
            .expect("remint after wall-clock expiry");
        assert_eq!(reminted_wall, "bearer-2");
        assert_eq!(minted_count.get(), 2);

        // Backward wall-clock jump invalidates cache even when monotonic Instant
        // barely advanced.
        let jumped_back_instant = post_sleep_instant + Duration::from_millis(1);
        let jumped_back_wall = post_sleep_wall - Duration::from_secs(5);
        let reminted_backward = memory
            .reuse_or_mint_at(jumped_back_instant, jumped_back_wall, next_token)
            .expect("remint after backward wall-clock jump");
        assert_eq!(reminted_backward, "bearer-3");
        assert_eq!(minted_count.get(), 3);

        // Monotonic expiry past half-lifetime invalidates cache even when wall
        // clock barely advanced.
        let reminted_monotonic = memory
            .reuse_or_mint_at(
                jumped_back_instant + Duration::from_secs(30),
                jumped_back_wall + Duration::from_millis(1),
                next_token,
            )
            .expect("remint after monotonic expiry");
        assert_eq!(reminted_monotonic, "bearer-4");
        assert_eq!(minted_count.get(), 4);
    }

    #[test]
    fn graphql_query_failure_omits_init_hint_for_live_graphql_execution_errors() {
        use super::{graphql_query_failure, ConfigClientError};
        use gents_protocol::database_error::{GraphqlFailure, PERMISSION_DENIED_CODE};
        use gents_protocol::graphql::GraphqlError;

        let local = "http://127.0.0.1:9191/api/v0/graphql";
        let remote = "https://node.example/api/v0/graphql";

        let execution_error =
            ConfigClientError::Protocol(GraphqlError::Database(GraphqlFailure::new(
                "query",
                serde_json::json!([{"message": "plan nesting depth exceeds limit"}]),
            )));
        let rendered = graphql_query_failure(local, &execution_error);
        assert!(
            rendered.contains("plan nesting depth exceeds limit"),
            "{rendered}"
        );
        assert!(!rendered.contains("gents init"), "{rendered}");
        assert!(!rendered.contains("Next:"), "{rendered}");

        let refused_error =
            ConfigClientError::Protocol(GraphqlError::Database(GraphqlFailure::new(
                "query",
                serde_json::json!([{
                    "message": "not authorized to perform operation",
                    "extensions": {"code": PERMISSION_DENIED_CODE}
                }]),
            )));
        let rendered = graphql_query_failure(local, &refused_error);
        assert!(
            rendered.contains("does not admit this identity"),
            "{rendered}"
        );

        let unreachable_error = ConfigClientError::Protocol(GraphqlError::RetriesExhausted {
            graphql: local.to_owned(),
        });
        let rendered = graphql_query_failure(local, &unreachable_error);
        assert!(rendered.contains("gents init"), "{rendered}");
        assert!(rendered.contains("gents runtime server"), "{rendered}");

        let remote_unreachable = ConfigClientError::Protocol(GraphqlError::RetriesExhausted {
            graphql: remote.to_owned(),
        });
        let rendered = graphql_query_failure(remote, &remote_unreachable);
        assert!(
            rendered.contains("Verify the GraphQL endpoint"),
            "{rendered}"
        );
    }
}
