//! The runtime's signed owner-staged route (Lean
//! `Identity.OwnerStaged.overHttp`): a client that reaches the runtime over
//! HTTP asks it to decide one owner-staged change, and the runtime decides it
//! in an embedded transaction as that client. Every node a client writes
//! through over loopback HTTP mounts it, the serving runtime as well as the
//! in-process nodes of offline commands, so a client change is decided the
//! same way whichever node serves it.

#[cfg(feature = "embedded-node")]
use std::sync::{Arc, OnceLock, Weak};

use chrono::{SecondsFormat, Utc};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::enrollment::{
    SIGNED_COMMAND_MAX_AGE_SECS, SIGNED_COMMAND_MAX_FUTURE_SKEW_SECS,
};
use gents_protocol::owner_staged::{
    OwnerStagedChange, OwnerStagedCommand, OwnerStagedRefusal, SeedEventCursorCommand,
    SeedEventCursorRequest, EVENT_CURSOR_SEED_PATH, OWNER_STAGED_COMMAND_VERSION,
    OWNER_STAGED_PATH,
};

use super::txn::StagedRelation;
#[cfg(feature = "embedded-node")]
use super::ConfigAccess;
use super::{ConfigClientError, GraphqlEndpoint, Result};
#[cfg(feature = "embedded-node")]
use crate::graphql::escape_graphql_string;

#[cfg(feature = "http-server")]
mod enrollment;
#[cfg(feature = "http-server")]
mod handler;
#[cfg(feature = "http-server")]
mod host;

pub(super) const PERMISSION_GRANT_PATH: &str = "/gents/node/permission";
pub(super) const ADMIN_GRANT_PATH: &str = "/gents/node/administrator";

/// Send `change` as one signed command to the runtime `endpoint` serves,
/// signed with the endpoint's held client key. A refusal is the same
/// `ConfigClientError` the embedded decision returns.
pub(super) async fn request(
    endpoint: &GraphqlEndpoint,
    change: &OwnerStagedChange,
    grant: bool,
) -> Result<()> {
    request_with_detached_epoch(endpoint, change, grant, None).await
}

pub(super) async fn request_detached(
    endpoint: &GraphqlEndpoint,
    change: &OwnerStagedChange,
    baseline_epoch: u64,
) -> Result<()> {
    request_with_detached_epoch(endpoint, change, true, Some(baseline_epoch)).await
}

struct SignedCommandPost<'a> {
    path: &'a str,
    detached_epoch: Option<u64>,
    collection: String,
    doc_id: String,
    allow_unmanaged: bool,
}

async fn post_signed_command<T>(
    endpoint: &GraphqlEndpoint,
    command: &T,
    target: SignedCommandPost<'_>,
) -> Result<()>
where
    T: serde::Serialize + Sync,
{
    let mut url = url::Url::parse(endpoint.url().trim()).map_err(|source| {
        ConfigClientError::ParseEndpoint {
            url: endpoint.url().to_owned(),
            source,
        }
    })?;
    url.set_path(target.path);
    url.set_query(None);
    url.set_fragment(None);
    let client = super::graphql::http_client().await?;
    let response = endpoint
        .send_resolving(|endpoint| {
            let mut request = client.post(url.clone()).json(command);
            if let Some(epoch) = target.detached_epoch {
                request = request.header(
                    super::relationship_fence::DETACHED_GRANT_EPOCH_HEADER,
                    epoch.to_string(),
                );
            }
            endpoint.authorize(request)
        })
        .await??;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response.text().await?;
    let code = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|body| serde_json::from_value::<OwnerStagedRefusal>(body["code"].clone()).ok());
    let SignedCommandPost {
        collection,
        doc_id,
        allow_unmanaged,
        ..
    } = target;
    Err(match code {
        Some(OwnerStagedRefusal::Denied) => {
            ConfigClientError::OwnerStagedRelationshipDenied { collection, doc_id }
        }
        Some(OwnerStagedRefusal::Unmanaged) if allow_unmanaged => {
            ConfigClientError::OwnerStagedRelationshipUnmanaged { collection, doc_id }
        }
        Some(OwnerStagedRefusal::OutOfKind) => {
            ConfigClientError::OwnerStagedTargetRefused { collection, doc_id }
        }
        _ => ConfigClientError::OwnerStagedRouteStatus { status, body },
    })
}

async fn request_with_detached_epoch(
    endpoint: &GraphqlEndpoint,
    change: &OwnerStagedChange,
    grant: bool,
    detached_epoch: Option<u64>,
) -> Result<()> {
    let staged = StagedRelation::of(change)?;
    let capability = endpoint.held_client_signing_capability()?.clone();
    let mut command = OwnerStagedCommand {
        version: OWNER_STAGED_COMMAND_VERSION,
        audience: endpoint.audience()?,
        change: change.clone(),
        grant,
        signer_did: capability.did().to_owned(),
        issued_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        nonce: uuid::Uuid::new_v4().simple().to_string(),
        sig: Vec::new(),
    };
    command.sig = capability.sign(command.signing_payload()).await?;
    post_signed_command(
        endpoint,
        &command,
        SignedCommandPost {
            path: OWNER_STAGED_PATH,
            detached_epoch,
            collection: staged.collection.to_owned(),
            doc_id: staged.doc_id,
            allow_unmanaged: true,
        },
    )
    .await
}

/// Send `seed` as one signed command to the runtime's cursor-seed route so the
/// runtime creates and owns the Node-scoped `EventSourceCursor`.
pub(super) async fn request_seed_event_cursor(
    endpoint: &GraphqlEndpoint,
    seed: &SeedEventCursorRequest,
) -> Result<()> {
    request_seed_event_cursor_with_epoch(endpoint, seed, None).await
}

pub(super) async fn request_seed_event_cursor_detached(
    endpoint: &GraphqlEndpoint,
    seed: &SeedEventCursorRequest,
    baseline_epoch: u64,
) -> Result<()> {
    request_seed_event_cursor_with_epoch(endpoint, seed, Some(baseline_epoch)).await
}

async fn request_seed_event_cursor_with_epoch(
    endpoint: &GraphqlEndpoint,
    seed: &SeedEventCursorRequest,
    detached_epoch: Option<u64>,
) -> Result<()> {
    let capability = endpoint.held_client_signing_capability()?.clone();
    let mut command = SeedEventCursorCommand {
        version: OWNER_STAGED_COMMAND_VERSION,
        audience: endpoint.audience()?,
        seed: seed.clone(),
        signer_did: capability.did().to_owned(),
        issued_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        nonce: uuid::Uuid::new_v4().simple().to_string(),
        sig: Vec::new(),
    };
    command.sig = capability.sign(command.signing_payload()).await?;
    post_signed_command(
        endpoint,
        &command,
        SignedCommandPost {
            path: EVENT_CURSOR_SEED_PATH,
            detached_epoch,
            collection: "EventSourceCursor".to_owned(),
            doc_id: seed.cursor_key(),
            allow_unmanaged: false,
        },
    )
    .await
}

/// The owner-staged route of one node. The node owns the HTTP server that
/// holds this route, so the route holds it weakly and answers 503 until
/// [`Self::serve`] binds it after the node starts.
#[cfg(feature = "embedded-node")]
#[derive(Clone, Default)]
pub struct OwnerStagedRoute {
    served: Arc<
        OnceLock<(
            Weak<EmbeddedNode>,
            Option<crate::identity::RuntimeAgentProof>,
        )>,
    >,
}

#[cfg(feature = "embedded-node")]
impl OwnerStagedRoute {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind the started node this route decides on and the runtime key that
    /// owns it; the route hands each verified client's decision only that
    /// key's derivation proof (`Identity.OwnerStaged.derivedAgents`). Only the
    /// first binding counts, and a key that is not the node's own identity
    /// leaves the route answering `starting`.
    pub fn serve(&self, node: &Arc<EmbeddedNode>, runtime: Arc<dyn crate::identity::NodeIdentity>) {
        if node.node_identity_did() != Some(runtime.did()) {
            tracing::error!(
                runtime_did = runtime.did(),
                node_did = node.node_identity_did(),
                "owner-staged route was handed a key that is not the node's identity"
            );
            return;
        }
        let _ = self.served.set((
            Arc::downgrade(node),
            crate::identity::RuntimeAgentProof::new(runtime),
        ));
    }

    /// The route, for `HttpConfig::with_authenticated_routes`.
    #[cfg(feature = "http-server")]
    pub fn router(&self) -> axum::Router {
        axum::Router::new()
            .route(
                &format!("/api/v0{PERMISSION_GRANT_PATH}"),
                axum::routing::post(enrollment::grant_permission).with_state(self.clone()),
            )
            .route(
                &format!("/api/v0{ADMIN_GRANT_PATH}"),
                axum::routing::post(enrollment::grant_administrator).with_state(self.clone()),
            )
            .route(
                &format!("/api/v0{}", super::host_grant::HOST_GRANT_PATH),
                axum::routing::post(host::grant_host).with_state(self.clone()),
            )
            .route(
                OWNER_STAGED_PATH,
                axum::routing::post(handler::owner_staged_handler).with_state(self.clone()),
            )
            .route(
                EVENT_CURSOR_SEED_PATH,
                axum::routing::post(handler::seed_event_cursor_handler).with_state(self.clone()),
            )
    }

    /// Wraps `router` so HTTP relationship revocations and detached grant
    /// completions share this node's revocation fence
    /// (`tla/DetachedGrantRevocationFence.tla`).
    #[cfg(feature = "http-server")]
    pub fn wrap_relationship_fence(&self, router: axum::Router) -> axum::Router {
        super::relationship_fence::wrap_relationship_fence(self.clone(), router).layer(
            axum::middleware::from_fn_with_state(
                self.clone(),
                super::configuration_publication::check,
            ),
        )
    }

    #[cfg(feature = "http-server")]
    pub(super) fn node(
        &self,
    ) -> Option<(
        Arc<EmbeddedNode>,
        Option<crate::identity::RuntimeAgentProof>,
    )> {
        let (node, proof) = self.served.get()?;
        Some((node.upgrade()?, proof.clone()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SignedCommandNonceError {
    #[error("signed command nonce requires the configured runtime identity")]
    RuntimeIdentity,
    #[error(transparent)]
    RuntimeDid(#[from] identity::Error),
    #[error("signed command nonce was already consumed")]
    Consumed,
    #[error("persisting the signed command nonce replay fence")]
    Persist(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub const NONCE_RETENTION_SECONDS: i64 = 5 * 60;
const _: () = assert!(
    NONCE_RETENTION_SECONDS > SIGNED_COMMAND_MAX_AGE_SECS + SIGNED_COMMAND_MAX_FUTURE_SKEW_SECS
);

/// Consume `signer_did`'s `nonce` once, as the runtime. Enrollment operator
/// commands and owner-staged commands share this one replay fence.
#[cfg(feature = "embedded-node")]
pub async fn consume_signed_command_nonce(
    node: &Arc<EmbeddedNode>,
    signer_did: &str,
    nonce: &str,
    now: chrono::DateTime<Utc>,
) -> std::result::Result<(), SignedCommandNonceError> {
    let runtime = identity::Did::new(
        node.node_identity_did()
            .ok_or(SignedCommandNonceError::RuntimeIdentity)?,
    )?;
    let access = ConfigAccess::local_as(node.clone(), runtime.clone());
    let nonce_key = gents_protocol::enrollment::derive_enrollment_id(
        "gents-enrollment-operator-nonce-v1",
        &[signer_did, nonce],
    );
    let expires_at = (now + chrono::Duration::seconds(NONCE_RETENTION_SECONDS))
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let now = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let nonce_key_escaped = escape_graphql_string(&nonce_key);
    let signer_did = escape_graphql_string(signer_did);
    let now_escaped = escape_graphql_string(&now);
    let expires_at = escape_graphql_string(&expires_at);
    let mutation = format!(
        r#"mutation {{
            delete_EnrollmentOperatorNonce(filter: {{ expires_at: {{ _lte: "{now_escaped}" }} }}) {{ _docID }}
            create_EnrollmentOperatorNonce(input: {{
                nonce_key: "{nonce_key_escaped}", admin_did: "{signer_did}",
                expires_at: "{expires_at}", consumed_at: "{now_escaped}", parent_linked: false
            }}) {{ _docID }}
        }}"#
    );
    let written = access
        .transact_write("config.consume_signed_command_nonce", |txn| {
            let (mutation, runtime) = (&mutation, &runtime);
            Box::pin(async move {
                let response = txn.execute(mutation).await?;
                let doc = crate::graphql::created_doc_id(&response, "EnrollmentOperatorNonce")?;
                super::maybe_link_deferred_operation_in_txn(
                    txn,
                    "EnrollmentOperatorNonce",
                    &doc,
                    runtime,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await;
    let Err(write_error) = written else {
        return Ok(());
    };
    let query = format!(
        r#"{{ EnrollmentOperatorNonce(filter: {{ nonce_key: {{ _eq: "{nonce_key_escaped}" }} }}) {{ nonce_key }} }}"#
    );
    let consumed = access.execute(&query).await.is_ok_and(|response| {
        gents_protocol::graphql::graphql_rows_from_response(&response, "EnrollmentOperatorNonce")
            .iter()
            .any(|row| row["nonce_key"].as_str() == Some(nonce_key.as_str()))
    });
    Err(if consumed {
        SignedCommandNonceError::Consumed
    } else {
        SignedCommandNonceError::Persist(write_error.into())
    })
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests;
