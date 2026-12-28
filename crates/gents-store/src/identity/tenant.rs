#[cfg(feature = "embedded-node")]
use std::sync::Arc;

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::graphql::graphql_rows_from_response;
use identity::Did;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config_client::{ConfigAccess, ConfigClientError, NodePermission};
use crate::graphql::escape_graphql_string;

/// Logical tenant identifier for single-user / default-tenant documents where
/// no explicit tenant name is specified. Non-null empty string preserves strict
/// DefraDB composite unique index enforcement across `["node_did", "tenant_id", ...]`.
pub const DEFAULT_TENANT_ID: &str = "";

/// Non-admin NAC permissions granted to an enrolled tenant owner or member
/// (Lean `Identity.Tenant.tenantMemberNacPermissions`). Holds ZERO
/// `add-nac-relation`, ZERO `delete-nac-relation`, and ZERO `bypass-dac`.
pub const TENANT_MEMBER_NAC_PERMISSIONS: &[NodePermission] = &[
    NodePermission::CollectionGet,
    NodePermission::DocumentRead,
    NodePermission::DocumentUpdate,
    NodePermission::DocumentDelete,
    NodePermission::DacRelationAdd,
    NodePermission::DacRelationDelete,
];

/// Non-admin NAC permissions for a pure-DB `TenantEngineer`
/// (Lean `Identity.Tenant.tenantEngineerNacPermissions`).
pub const TENANT_ENGINEER_NAC_PERMISSIONS: &[NodePermission] = &[
    NodePermission::CollectionGet,
    NodePermission::DocumentRead,
    NodePermission::DocumentUpdate,
    NodePermission::DacRelationAdd,
    NodePermission::DacRelationDelete,
    NodePermission::NacStatus,
    NodePermission::DacPolicyAdd,
];

/// NAC permissions revoked when suspending a tenant or revoking a member's last
/// active tenant membership (Lean `Identity.Tenant.suspensionRevokedNacPermissions`).
/// Revoking `DocumentRead` immediately terminates live SSE subscriptions via
/// `ShutdownStreams` and blocks direct HTTP GraphQL reads.
pub const SUSPENSION_REVOKED_NAC_PERMISSIONS: &[NodePermission] = &[
    NodePermission::CollectionGet,
    NodePermission::DocumentRead,
    NodePermission::DocumentUpdate,
    NodePermission::DocumentDelete,
    NodePermission::DacRelationAdd,
    NodePermission::DacRelationDelete,
];

#[derive(Debug, Error)]
pub enum TenantError {
    #[error("tenant identifier must not be empty")]
    EmptyTenantId,
    #[error("tenant identifier {tenant_id:?} must not contain \"::\"")]
    InvalidTenantId { tenant_id: String },
    #[error("tenant {tenant_id:?} is suspended or not registered on node {node_did:?}")]
    TenantSuspended { node_did: String, tenant_id: String },
    #[error("tenant {tenant_id:?} was not found on node {node_did:?}")]
    TenantNotFound { node_did: String, tenant_id: String },
    #[error("node {node_did:?} was not found for tenant operation")]
    NodeNotFound { node_did: String },
    #[error("invalid DID {did:?}: {reason}")]
    InvalidDid { did: String, reason: String },
    #[error("store operation failed: {0}")]
    Store(#[from] ConfigClientError),
    #[error("unexpected store payload: {0}")]
    Payload(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenantRole {
    Owner,
    Administrator,
    Member,
}

impl TenantRole {
    pub const fn acp_relation_name(self) -> &'static str {
        match self {
            Self::Owner => "tenant_owner",
            Self::Administrator => "administrator",
            Self::Member => "member",
        }
    }

    pub const fn nac_permissions(self) -> &'static [NodePermission] {
        match self {
            Self::Owner | Self::Member => TENANT_MEMBER_NAC_PERMISSIONS,
            Self::Administrator => TENANT_ENGINEER_NAC_PERMISSIONS,
        }
    }
}

/// External tenant user enrollment role (Lean `Identity.TenantEnrollment.UserEnrollmentRole`):
/// strictly `.owner` or `.member` — impossible by construction to mint
/// `tenants#administrator`, `nodes#administrator`, or `bypass-dac`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserEnrollmentRole {
    Owner,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TenantEnrollmentPlan {
    pub acp_relation: &'static str,
    pub nac_permissions: &'static [NodePermission],
}

impl UserEnrollmentRole {
    pub const fn to_tenant_role(self) -> TenantRole {
        match self {
            Self::Owner => TenantRole::Owner,
            Self::Member => TenantRole::Member,
        }
    }

    pub const fn acp_relation_name(self) -> &'static str {
        self.to_tenant_role().acp_relation_name()
    }

    /// Production enrollment plan consumed by [`enroll_tenant_member`] and
    /// [`enroll_tenant_member_receipt`] (Lean `Identity.TenantEnrollment.derivedTuples`).
    pub const fn enrollment_plan(self) -> TenantEnrollmentPlan {
        TenantEnrollmentPlan {
            acp_relation: self.acp_relation_name(),
            nac_permissions: self.to_tenant_role().nac_permissions(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantDerivedRoleSummary {
    pub acp_relation: &'static str,
    pub grants_node_admin: bool,
    pub grants_tenant_administrator: bool,
    pub grants_bypass_dac: bool,
    pub nac_permissions: Vec<String>,
}

/// Derive the summary directly from the production [`UserEnrollmentRole::enrollment_plan`].
pub fn derived_tenant_enrollment_tuples(role: UserEnrollmentRole) -> TenantDerivedRoleSummary {
    let plan = role.enrollment_plan();
    let nac_permissions = plan
        .nac_permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect::<Vec<_>>();
    let grants_bypass_dac = plan.nac_permissions.contains(&NodePermission::DacBypass);
    let grants_node_admin = plan
        .nac_permissions
        .contains(&NodePermission::NacRelationAdd)
        || plan
            .nac_permissions
            .contains(&NodePermission::NacRelationDelete);
    TenantDerivedRoleSummary {
        acp_relation: plan.acp_relation,
        grants_node_admin,
        grants_tenant_administrator: plan.acp_relation == "administrator",
        grants_bypass_dac,
        nac_permissions,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NacSuspensionOutcome {
    pub graphql_read: bool,
    pub graphql_write: bool,
    pub sse_remains_open: bool,
}

/// Pure NAC suspension decision matching Lean `Identity.Tenant.suspendTenantNac` +
/// `nacPermitsGraphqlRead` / `nacPermitsGraphqlWrite` / `sseStreamRemainsOpen`.
pub fn decide_nac_suspension(
    is_admin: bool,
    is_node_tier: bool,
    has_active_tenant: bool,
) -> NacSuspensionOutcome {
    if is_admin || is_node_tier || has_active_tenant {
        NacSuspensionOutcome {
            graphql_read: true,
            graphql_write: true,
            sse_remains_open: true,
        }
    } else {
        NacSuspensionOutcome {
            graphql_read: false,
            graphql_write: false,
            sse_remains_open: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTenant {
    pub tenant_id: String,
    pub tenant_doc_id: String,
    pub registration_doc_id: String,
}

#[cfg(feature = "embedded-node")]
fn parse_did(did: &str) -> Result<Did, TenantError> {
    Did::new(did).map_err(|err| TenantError::InvalidDid {
        did: did.to_owned(),
        reason: err.to_string(),
    })
}

#[cfg(feature = "embedded-node")]
async fn find_node_doc_id(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Option<String>, TenantError> {
    let query = format!(
        r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(node_did)
    );
    let response = access.execute(&query).await?;
    let rows = graphql_rows_from_response(&response, "Node");
    Ok(match rows.as_slice() {
        [row] => row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

#[cfg(feature = "embedded-node")]
async fn find_tenant_doc_id(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
) -> Result<Option<String>, TenantError> {
    let runtime_did = parse_did(node_did)?;
    let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime_did);
    let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
        return Ok(None);
    };
    find_filed_doc_id(access, "Tenant", (&node_doc_id, node_did), tenant_id).await
}

/// The `Tenant` or `TenantRegistration` filed under the Node `node_doc_id` that
/// also names it: the `node_did` a row spells is its author's claim and alone
/// files nothing.
#[cfg(feature = "embedded-node")]
async fn find_filed_doc_id(
    access: &ConfigAccess,
    collection: &str,
    (node_doc_id, node_did): (&str, &str),
    tenant_id: &str,
) -> Result<Option<String>, TenantError> {
    let query = format!(
        r#"{{ {collection}(filter: {{ _nodeID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }}, tenant_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(node_doc_id),
        escape_graphql_string(node_did),
        escape_graphql_string(tenant_id),
    );
    let response = access.execute(&query).await?;
    let rows = graphql_rows_from_response(&response, collection);
    Ok(match rows.as_slice() {
        [row] => row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

pub fn validate_tenant_id(tenant_id: &str) -> Result<(), TenantError> {
    if tenant_id.trim().is_empty() {
        return Err(TenantError::EmptyTenantId);
    }
    if tenant_id.contains("::") {
        return Err(TenantError::InvalidTenantId {
            tenant_id: tenant_id.to_owned(),
        });
    }
    Ok(())
}

/// Create a `Tenant` + active `TenantRegistration` on `node_did`, linking both
/// to the hosting `Node`, granting `tenants#tenant_owner` to `owner_did`, and
/// granting non-admin `TENANT_MEMBER_NAC_PERMISSIONS` to `owner_did` (never
/// `nodes#administrator`, never `bypass-dac`).
///
/// The `Tenant` document is created under the hosting runtime's custodian
/// identity (`nac_access`) rather than `node_admin_access`, so `node_admin`
/// holds no native document ownership over tenant data while retaining
/// `TenantRegistration` control for suspension/reactivation.
#[cfg(feature = "embedded-node")]
pub async fn create_tenant(
    node_admin_access: &ConfigAccess,
    nac_access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
    display_name: &str,
    owner_did: &str,
    default_tenant: bool,
) -> Result<CreatedTenant, TenantError> {
    validate_tenant_id(tenant_id)?;
    let owner = parse_did(owner_did)?;
    let node_doc_id = find_node_doc_id(node_admin_access, node_did)
        .await?
        .ok_or_else(|| TenantError::NodeNotFound {
            node_did: node_did.to_owned(),
        })?;
    let _node = nac_access.local_node().ok_or_else(|| {
        TenantError::Payload("local embedded node required for tenant custodian".into())
    })?;
    let now = chrono::Utc::now().to_rfc3339();
    let tenant_vars = serde_json::json!({
        "input": {
            "_nodeID": node_doc_id,
            "tenant_id": tenant_id,
            "node_did": node_did,
            "display_name": display_name,
            "default_tenant": default_tenant,
            "created_at": now,
            "updated_at": now,
        }
    });
    // Create the `Tenant` root document under the hosting runtime's custodian
    // identity (`nac_access`) rather than `node_admin_access`, so `node_admin`
    // holds ZERO ambient DefraDB document ownership over any tenant's data
    // (`Identity.Tenant.node_admin_has_no_ambient_tenant_access`).
    let tenant_doc_id = nac_access
        .transact_write("tenant.create", |txn| {
            let vars = tenant_vars.clone();
            let owner = owner.clone();
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: TenantMutationInputArg!) { create_Tenant(input: $input) { _docID } }",
                        &vars,
                        gents_protocol::schemas::TENANT,
                    )
                    .await?;
                let doc_id = crate::graphql::created_doc_id(&created, "Tenant")
                    .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
                txn.add_actor_relationship("Tenant", &doc_id, "tenant_owner", &owner)
                    .await?;
                Ok::<_, ConfigClientError>(doc_id)
            })
        })
        .await?;

    let reg_vars = serde_json::json!({
        "input": {
            "_nodeID": node_doc_id,
            "tenant_id": tenant_id,
            "node_did": node_did,
            "tenant_doc_id": tenant_doc_id,
            "status": "active",
            "created_at": now,
            "updated_at": now,
        }
    });
    let registration_doc_id = node_admin_access
        .transact_write("tenant_registration.create", |txn| {
            let vars = reg_vars.clone();
            Box::pin(async move {
                let reg_created = txn
                    .execute_client_signed_create(
                        "mutation($input: TenantRegistrationMutationInputArg!) { create_TenantRegistration(input: $input) { _docID } }",
                        &vars,
                        gents_protocol::schemas::TENANT_REGISTRATION,
                    )
                    .await?;
                let reg_id = crate::graphql::created_doc_id(&reg_created, "TenantRegistration")
                    .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
                Ok::<_, ConfigClientError>(reg_id)
            })
        })
        .await?;

    grant_nac_permissions(nac_access, &owner, TENANT_MEMBER_NAC_PERMISSIONS).await?;

    Ok(CreatedTenant {
        tenant_id: tenant_id.to_owned(),
        tenant_doc_id,
        registration_doc_id,
    })
}

/// Ensure a default `Tenant` (`tenant_id = "default"`) and its active
/// `TenantRegistration` exist on a single-user home, reconciling each stage
/// idempotently across transaction boundaries so partial failure recovers
/// cleanly on retry.
#[cfg(feature = "embedded-node")]
pub async fn ensure_default_tenant(
    node_admin_access: &ConfigAccess,
    nac_access: &ConfigAccess,
    node_did: &str,
    owner_did: &str,
) -> Result<CreatedTenant, TenantError> {
    const DEFAULT_TENANT_NAME: &str = "default";
    let owner = parse_did(owner_did)?;
    let node_doc_id = find_node_doc_id(node_admin_access, node_did)
        .await?
        .ok_or_else(|| TenantError::NodeNotFound {
            node_did: node_did.to_owned(),
        })?;
    let now = chrono::Utc::now().to_rfc3339();
    let tenant_doc_id = match find_filed_doc_id(
        nac_access,
        "Tenant",
        (&node_doc_id, node_did),
        DEFAULT_TENANT_NAME,
    )
    .await?
    {
        Some(existing) => {
            nac_access
                .add_actor_relationship("Tenant", &existing, "tenant_owner", &owner)
                .await?;
            existing
        }
        None => {
            let tenant_vars = serde_json::json!({
                "input": {
                    "_nodeID": node_doc_id,
                    "tenant_id": DEFAULT_TENANT_NAME,
                    "node_did": node_did,
                    "display_name": "Default",
                    "default_tenant": true,
                    "created_at": now,
                    "updated_at": now,
                }
            });
            nac_access
                .transact_write("tenant.ensure_default", |txn| {
                    let vars = tenant_vars.clone();
                    let owner = owner.clone();
                    Box::pin(async move {
                        let created = txn
                            .execute_client_signed_create(
                                "mutation($input: TenantMutationInputArg!) { create_Tenant(input: $input) { _docID } }",
                                &vars,
                                gents_protocol::schemas::TENANT,
                            )
                            .await?;
                        let doc_id = crate::graphql::created_doc_id(&created, "Tenant")
                            .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
                        txn.add_actor_relationship("Tenant", &doc_id, "tenant_owner", &owner)
                            .await?;
                        Ok::<_, ConfigClientError>(doc_id)
                    })
                })
                .await?
        }
    };
    let registration_doc_id = match find_filed_doc_id(
        node_admin_access,
        "TenantRegistration",
        (&node_doc_id, node_did),
        DEFAULT_TENANT_NAME,
    )
    .await?
    {
        Some(existing) => existing,
        None => {
            let reg_vars = serde_json::json!({
                "input": {
                    "_nodeID": node_doc_id,
                    "tenant_id": DEFAULT_TENANT_NAME,
                    "node_did": node_did,
                    "tenant_doc_id": tenant_doc_id,
                    "status": "active",
                    "created_at": now,
                    "updated_at": now,
                }
            });
            node_admin_access
                    .transact_write("tenant_registration.ensure_default", |txn| {
                        let vars = reg_vars.clone();
                        Box::pin(async move {
                            let reg_created = txn
                                .execute_client_signed_create(
                                    "mutation($input: TenantRegistrationMutationInputArg!) { create_TenantRegistration(input: $input) { _docID } }",
                                    &vars,
                                    gents_protocol::schemas::TENANT_REGISTRATION,
                                )
                                .await?;
                            let reg_id = crate::graphql::created_doc_id(
                                &reg_created,
                                "TenantRegistration",
                            )
                            .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
                            Ok::<_, ConfigClientError>(reg_id)
                        })
                    })
                    .await?
        }
    };
    grant_nac_permissions(nac_access, &owner, TENANT_MEMBER_NAC_PERMISSIONS).await?;
    Ok(CreatedTenant {
        tenant_id: DEFAULT_TENANT_NAME.to_owned(),
        tenant_doc_id,
        registration_doc_id,
    })
}

#[cfg(feature = "embedded-node")]
mod embedded_tenant {
    use super::*;

    /// Whether `tenant_id` has a live `TenantRegistration` on `node_did`
    /// (Lean `Identity.Tenant.tenantActive`). Evaluated under the hosting Node
    /// identity (`runtime_reader` on `Node` -> `tenant_registrations#read`).
    pub async fn is_tenant_active(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        tenant_id: &str,
    ) -> Result<bool, TenantError> {
        if tenant_id.is_empty() {
            return Ok(true);
        }
        let runtime_did = parse_did(node_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime_did);
        let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
            return Ok(false);
        };
        let registration = find_filed_doc_id(
            &runtime_access,
            "TenantRegistration",
            (&node_doc_id, node_did),
            tenant_id,
        )
        .await?;
        Ok(registration.is_some())
    }

    /// List all `tenant_id`s visible to `actor_did` on `node_did`
    /// (Lean `Identity.Tenant.actorTenants`).
    pub async fn resolve_actor_tenants(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        actor_did: &str,
    ) -> Result<Vec<String>, TenantError> {
        let runtime_did = parse_did(node_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime_did);
        let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
            return Ok(Vec::new());
        };
        let actor = parse_did(actor_did)?;
        let actor_access = ConfigAccess::local_as(Arc::clone(node), actor);
        let query = format!(
            r#"{{ Tenant(filter: {{ _nodeID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }} }}) {{ tenant_id }} }}"#,
            escape_graphql_string(&node_doc_id),
            escape_graphql_string(node_did),
        );
        let response = actor_access.execute(&query).await?;
        let mut tenants = Vec::new();
        for row in graphql_rows_from_response(&response, "Tenant") {
            if let Some(id) = row.get("tenant_id").and_then(serde_json::Value::as_str) {
                if !tenants.iter().any(|existing| existing == id) {
                    tenants.push(id.to_owned());
                }
            }
        }
        Ok(tenants)
    }

    /// Whether `actor_did` is authorized to act under `acting_tenant` on `node_did`
    /// (Lean `Identity.Tenant.actorTenantActive`):
    /// - `Some(t)` (non-empty): `t` must be actively registered AND `actor_did`
    ///   must be able to read `Tenant` `t`.
    /// - `None` or `Some("")`: reserved for node-tier actors holding `Node#read`.
    pub async fn actor_tenant_active(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        actor_did: &str,
        acting_tenant: Option<&str>,
    ) -> Result<bool, TenantError> {
        match acting_tenant.filter(|t| !t.is_empty()) {
            Some(tenant_id) => {
                if !is_tenant_active(node, node_did, tenant_id).await? {
                    return Ok(false);
                }
                let actor = parse_did(actor_did)?;
                let actor_access = ConfigAccess::local_as(Arc::clone(node), actor);
                Ok(find_tenant_doc_id(node, &actor_access, node_did, tenant_id)
                    .await?
                    .is_some())
            }
            None => is_node_tier_actor(node, node_did, actor_did).await,
        }
    }

    /// Whether `actor_did` holds ACP `nodes#read` on `node_did`
    /// (Lean `Identity.Tenant.isNodeTierActor`), evaluated as a pure named ACP
    /// capability check so it works even if `actor_did`'s NAC is suspended.
    pub async fn is_node_tier_actor(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        actor_did: &str,
    ) -> Result<bool, TenantError> {
        let runtime = parse_did(node_did)?;
        let actor = parse_did(actor_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime.clone());
        let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
            return Ok(false);
        };
        ConfigAccess::transact_local_readonly(
            node,
            Some(runtime),
            "tenant.node_tier_check",
            |txn| {
                let actor = actor.clone();
                let node_doc_id = node_doc_id.clone();
                Box::pin(async move {
                    txn.actor_holds_document_permission(
                        &actor,
                        "Node",
                        std::slice::from_ref(&node_doc_id),
                        defra_node::DocumentAccessMode::Named {
                            permission: "read".to_owned(),
                            node_permission: NodePermission::DocumentRead,
                        },
                    )
                    .await
                })
            },
        )
        .await
        .map_err(TenantError::from)
    }

    /// Whether `actor_did` holds ACP `nodes#update` on `node_did`
    /// (Lean `SelfConfig.TenantToolsCeiling` / `Identity.Tenant.isPinnedHostingNodeAdmin`).
    pub async fn actor_holds_node_update(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        actor_did: &str,
    ) -> Result<bool, TenantError> {
        let runtime = parse_did(node_did)?;
        let actor = parse_did(actor_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime.clone());
        let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
            return Ok(false);
        };
        ConfigAccess::transact_local_readonly(
            node,
            Some(runtime),
            "tenant.node_update_check",
            |txn| {
                let actor = actor.clone();
                let node_doc_id = node_doc_id.clone();
                Box::pin(async move {
                    txn.actor_holds_document_permission(
                        &actor,
                        "Node",
                        std::slice::from_ref(&node_doc_id),
                        defra_node::DocumentAccessMode::Named {
                            permission: "update".to_owned(),
                            node_permission: NodePermission::DocumentUpdate,
                        },
                    )
                    .await
                })
            },
        )
        .await
        .map_err(TenantError::from)
    }

    /// Whether `actor_did` holds ACP `shared_inference_backends#use` on
    /// `backend_doc_id` (`InferenceBackendMetadata`), checked via pure named ACP
    /// capability evaluation (never conflated with metadata `read`).
    pub async fn actor_holds_shared_backend_use(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        backend_doc_id: &str,
        actor_did: &str,
    ) -> Result<bool, TenantError> {
        let runtime = parse_did(node_did)?;
        let actor = parse_did(actor_did)?;
        let backend_doc = backend_doc_id.to_owned();
        ConfigAccess::transact_local_readonly(
            node,
            Some(runtime),
            "tenant.shared_backend_use_check",
            |txn| {
                let actor = actor.clone();
                let backend_doc = backend_doc.clone();
                Box::pin(async move {
                    txn.actor_holds_document_permission(
                        &actor,
                        "InferenceBackendMetadata",
                        std::slice::from_ref(&backend_doc),
                        defra_node::DocumentAccessMode::Named {
                            permission: "use".to_owned(),
                            node_permission: NodePermission::DocumentRead,
                        },
                    )
                    .await
                })
            },
        )
        .await
        .map_err(TenantError::from)
    }

    /// ACP-verified tier and tenant binding of an `Agent` on `node_did`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AgentTenantTier {
        pub found: bool,
        pub tenant_id: Option<String>,
        pub stored_provisioned_as_node_admin: bool,
        pub owner_holds_node_update: bool,
        pub agent_holds_node_update: bool,
    }

    impl AgentTenantTier {
        /// Fail-closed default when an agent row cannot be resolved or verified.
        pub fn fail_closed() -> Self {
            Self {
                found: false,
                tenant_id: None,
                stored_provisioned_as_node_admin: false,
                owner_holds_node_update: false,
                agent_holds_node_update: false,
            }
        }

        /// True only when the agent was created by an ACP `nodes#update` holder,
        /// carries `provisioned_as_node_admin = true`, currently holds
        /// `nodes#update`, and is not bound to a tenant.
        pub fn effective_provisioned_as_node_admin(&self) -> bool {
            self.found
                && self.tenant_id.is_none()
                && self.stored_provisioned_as_node_admin
                && self.owner_holds_node_update
                && self.agent_holds_node_update
        }

        /// Whether the agent MUST be clamped by `TenantToolsCeiling`:
        /// fails CLOSED when the agent is missing, bound to any tenant, or owned
        /// by a creator who does not hold ACP `nodes#update`.
        pub fn is_tenant_bounded(&self) -> bool {
            !self.found || self.tenant_id.is_some() || !self.owner_holds_node_update
        }
    }

    /// Resolve an `Agent`'s ACP-verified tier and tenant binding as the hosting
    /// runtime (`node_did`), checking the cryptographic DefraDB document `owner`
    /// against ACP `nodes#update` so client-supplied `tenant_id: ""` or
    /// `provisioned_as_node_admin: true` cannot defeat `TenantToolsCeiling`.
    pub async fn resolve_agent_tier(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        agent_did: &str,
    ) -> Result<AgentTenantTier, TenantError> {
        let runtime = parse_did(node_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime.clone());
        let query = format!(
            r#"{{ Agent(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID tenant_id provisioned_as_node_admin }} }}"#,
            escape_graphql_string(node_did),
            escape_graphql_string(agent_did),
        );
        let response = runtime_access.execute(&query).await?;
        let Some(row) = graphql_rows_from_response(&response, "Agent")
            .into_iter()
            .next()
        else {
            return Ok(AgentTenantTier::fail_closed());
        };
        let Some(agent_doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) else {
            return Ok(AgentTenantTier::fail_closed());
        };
        let tenant_id = row
            .get("tenant_id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let stored_provisioned_as_node_admin = row
            .get("provisioned_as_node_admin")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let doc_id_for_txn = agent_doc_id.to_owned();
        let doc_owner = ConfigAccess::transact_local_readonly(
            node,
            Some(runtime),
            "tenant.agent_owner_check",
            |txn| {
                let doc_id = doc_id_for_txn.clone();
                Box::pin(async move {
                    let owners = txn
                        .document_owners("Agent", std::slice::from_ref(&doc_id))
                        .await?;
                    Ok::<_, ConfigClientError>(
                        owners
                            .into_iter()
                            .find(|observed| observed.doc_id == doc_id && observed.visible)
                            .and_then(|observed| observed.owner),
                    )
                })
            },
        )
        .await?;
        let owner_holds_node_update = match doc_owner {
            Some(owner_did) => actor_holds_node_update(node, node_did, owner_did.as_str()).await?,
            None => false,
        };
        let agent_holds_node_update = actor_holds_node_update(node, node_did, agent_did).await?;
        Ok(AgentTenantTier {
            found: true,
            tenant_id,
            stored_provisioned_as_node_admin,
            owner_holds_node_update,
            agent_holds_node_update,
        })
    }

    /// Resolve an `Agent`'s ACP-verified `(tenant_id, effective_provisioned_as_node_admin)`.
    pub async fn resolve_agent_tenant_binding(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        agent_did: &str,
    ) -> Result<(Option<String>, bool), TenantError> {
        let tier = resolve_agent_tier(node, node_did, agent_did).await?;
        Ok((
            tier.tenant_id.clone(),
            tier.effective_provisioned_as_node_admin(),
        ))
    }

    /// Check whether an `Agent` (or its bound tenant) is active for inference /
    /// automation dispatch on `node_did`. Agents bound to a tenant or created by a
    /// non-Node-admin MUST belong to an actively registered tenant.
    pub async fn agent_dispatch_tenant_active(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        agent_did: &str,
    ) -> Result<bool, TenantError> {
        if node.get_collection("Tenant").ok().flatten().is_none()
            || node.get_collection("Agent").ok().flatten().is_none()
        {
            return Ok(true);
        }
        let tier = resolve_agent_tier(node, node_did, agent_did).await?;
        match tier.tenant_id.as_deref() {
            Some(tid) => actor_tenant_active(node, node_did, agent_did, Some(tid)).await,
            None => {
                if !tier.found || !tier.owner_holds_node_update {
                    return has_any_active_tenant(node, node_did, agent_did).await;
                }
                if has_any_active_tenant(node, node_did, agent_did).await? {
                    return Ok(true);
                }
                let tenants = resolve_actor_tenants(node, node_did, agent_did).await?;
                if tenants.is_empty() {
                    return Ok(true);
                }
                is_node_tier_actor(node, node_did, agent_did).await
            }
        }
    }

    /// Enrollment receipt returned by [`enroll_tenant_member_receipt`], recording
    /// whether `member_did` already held a direct ACP relation prior to this
    /// enrollment so [`revoke_tenant_member_receipt`] never deletes a pre-existing
    /// direct grant (`Identity.TenantEnrollment.preexisting_direct_grant_preserved`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TenantEnrollmentReceipt {
        pub tenant_id: String,
        pub member_did: String,
        pub role: UserEnrollmentRole,
        pub had_preexisting_relation: bool,
        pub withdrawn: bool,
    }

    /// Enroll `member_did` into `tenant_id` and return a [`TenantEnrollmentReceipt`]
    /// capturing whether the member already held a live relation on `tenant_id`.
    pub async fn enroll_tenant_member_receipt(
        node: &Arc<EmbeddedNode>,
        approver_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        tenant_id: &str,
        member_did: &str,
        role: UserEnrollmentRole,
    ) -> Result<TenantEnrollmentReceipt, TenantError> {
        if !is_tenant_active(node, node_did, tenant_id).await? {
            return Err(TenantError::TenantSuspended {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            });
        }
        let member = parse_did(member_did)?;
        let tenant_doc_id = find_tenant_doc_id(node, approver_access, node_did, tenant_id)
            .await?
            .ok_or_else(|| TenantError::TenantNotFound {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            })?;
        let plan = role.enrollment_plan();
        let existing = approver_access
            .list_document_relationships("Tenant", &tenant_doc_id)
            .await?;
        let had_preexisting_relation = existing
            .iter()
            .any(|edge| edge.relation == plan.acp_relation && edge.subject == member_did);
        if !had_preexisting_relation {
            approver_access
                .add_actor_relationship("Tenant", &tenant_doc_id, plan.acp_relation, &member)
                .await?;
        }
        grant_nac_permissions(nac_access, &member, plan.nac_permissions).await?;
        Ok(TenantEnrollmentReceipt {
            tenant_id: tenant_id.to_owned(),
            member_did: member_did.to_owned(),
            role,
            had_preexisting_relation,
            withdrawn: false,
        })
    }

    /// Withdraw a [`TenantEnrollmentReceipt`]. Always admissible even when the
    /// tenant is suspended (`Identity.TenantEnrollment.revoke_always_admissible`).
    /// Deletes the ACP relation only when this enrollment minted it (preserving
    /// pre-existing direct ACP grants).
    pub async fn revoke_tenant_member_receipt(
        node: &Arc<EmbeddedNode>,
        approver_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        receipt: &mut TenantEnrollmentReceipt,
    ) -> Result<(), TenantError> {
        receipt.withdrawn = true;
        if !receipt.had_preexisting_relation {
            revoke_tenant_member(
                node,
                approver_access,
                nac_access,
                node_did,
                &receipt.tenant_id,
                &receipt.member_did,
                receipt.role.to_tenant_role(),
            )
            .await?;
        }
        Ok(())
    }

    /// Enroll `member_did` into `tenant_id` with `UserEnrollmentRole` (`Owner` or
    /// `Member`). Refuses enrollment if `tenant_id` is suspended!
    pub async fn enroll_tenant_member(
        node: &Arc<EmbeddedNode>,
        approver_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        tenant_id: &str,
        member_did: &str,
        role: UserEnrollmentRole,
    ) -> Result<(), TenantError> {
        if !is_tenant_active(node, node_did, tenant_id).await? {
            return Err(TenantError::TenantSuspended {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            });
        }
        let member = parse_did(member_did)?;
        let tenant_doc_id = find_tenant_doc_id(node, approver_access, node_did, tenant_id)
            .await?
            .ok_or_else(|| TenantError::TenantNotFound {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            })?;
        let plan = role.enrollment_plan();
        approver_access
            .add_actor_relationship("Tenant", &tenant_doc_id, plan.acp_relation, &member)
            .await?;
        grant_nac_permissions(nac_access, &member, plan.nac_permissions).await?;
        Ok(())
    }

    /// Revoke `member_did`'s `role` on `tenant_id`.
    ///
    /// **Always admissible while suspended (`Identity.TenantEnrollment.revoke_always_admissible`):**
    /// NEVER requires `is_tenant_active`! After removing the ACP relation, if
    /// `member_did` is non-node-tier and holds zero remaining active tenants,
    /// revokes `SUSPENSION_REVOKED_NAC_PERMISSIONS` immediately in DefraDB NAC.
    pub async fn revoke_tenant_member(
        node: &Arc<EmbeddedNode>,
        approver_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        tenant_id: &str,
        member_did: &str,
        role: TenantRole,
    ) -> Result<(), TenantError> {
        let member = parse_did(member_did)?;
        let tenant_doc_id = find_tenant_doc_id(node, nac_access, node_did, tenant_id)
            .await?
            .ok_or_else(|| TenantError::TenantNotFound {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            })?;
        if is_tenant_active(node, node_did, tenant_id).await? {
            approver_access
                .delete_actor_relationship(
                    "Tenant",
                    &tenant_doc_id,
                    role.acp_relation_name(),
                    &member,
                )
                .await?;
        } else {
            // While a tenant is suspended its owner's NAC (`DacRelationDelete`,
            // `DocumentDelete`) is revoked, yet `revoke_always_admissible` MUST
            // still admit revoking a compromised member once the approver's live
            // ACP standing (`tenants#tenant_owner` or `nodes#update`) is verified.
            let approver_did = approver_access
                .actor_did()
                .ok_or_else(|| TenantError::Payload("revocation approver DID missing".into()))?;
            let live_rels = nac_access
                .list_document_relationships("Tenant", &tenant_doc_id)
                .await?;
            let is_tenant_owner = live_rels
                .iter()
                .any(|rel| rel.relation == "tenant_owner" && rel.subject == approver_did);
            let is_node_admin = actor_holds_node_update(node, node_did, &approver_did).await?;
            if !is_tenant_owner && !is_node_admin {
                return Err(TenantError::Payload(
                    "approver lacks tenants#tenant_owner or nodes#administrator standing".into(),
                ));
            }
            nac_access
                .delete_actor_relationship(
                    "Tenant",
                    &tenant_doc_id,
                    role.acp_relation_name(),
                    &member,
                )
                .await?;
        }
        suspend_actor_nac_if_no_active_tenants(node, nac_access, node_did, member_did).await?;
        Ok(())
    }

    /// Suspend `tenant_id` natively in ACP + NAC (`Identity.Tenant.suspendTenantNac`):
    /// 1. Deletes `TenantRegistration` so `is_tenant_active` immediately becomes `false`.
    /// 2. For every DID in `member_dids` that is non-node-tier and has zero
    ///    remaining active tenants, revokes `SUSPENSION_REVOKED_NAC_PERMISSIONS`
    ///    in DefraDB NAC so direct HTTP GraphQL queries/mutations and live SSE
    ///    streams (`ShutdownStreams`) terminate immediately.
    pub async fn suspend_tenant(
        node: &Arc<EmbeddedNode>,
        node_admin_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        tenant_id: &str,
        member_dids: &[&str],
    ) -> Result<(), TenantError> {
        let node_doc_id = find_node_doc_id(node_admin_access, node_did)
            .await?
            .ok_or_else(|| TenantError::NodeNotFound {
                node_did: node_did.to_owned(),
            })?;
        if let Some(reg_doc_id) = find_filed_doc_id(
            node_admin_access,
            "TenantRegistration",
            (&node_doc_id, node_did),
            tenant_id,
        )
        .await?
        {
            node_admin_access
                .transact_write("tenant_registration.suspend", |txn| {
                    let reg_doc = reg_doc_id.clone();
                    Box::pin(async move {
                        txn.delete_document_with_schema(
                            "TenantRegistration",
                            &reg_doc,
                            gents_protocol::schemas::TENANT_REGISTRATION,
                        )
                        .await
                    })
                })
                .await?;
        }
        let mut actors = rapidhash::RapidHashSet::default();
        for member_did in member_dids {
            actors.insert((*member_did).to_owned());
        }
        if let Some(tenant_doc_id) =
            find_tenant_doc_id(node, nac_access, node_did, tenant_id).await?
        {
            for rel in nac_access
                .list_document_relationships("Tenant", &tenant_doc_id)
                .await?
            {
                if matches!(
                    rel.relation.as_str(),
                    "tenant_owner" | "administrator" | "member" | "mailbox_recipient"
                ) && rel.subject.starts_with("did:")
                {
                    actors.insert(rel.subject);
                }
            }
        }
        for actor_did in &actors {
            suspend_actor_nac_if_no_active_tenants(node, nac_access, node_did, actor_did).await?;
        }
        Ok(())
    }

    /// Reactivate a suspended `tenant_id` (`Identity.Tenant.reactivateTenantNac`):
    /// 1. Restores `TenantRegistration` (`status = "active"`).
    /// 2. For each `(member_did, role)` that STILL holds a live ACP membership on
    ///    `Tenant` (never resurrecting a member revoked while suspended!), restores
    ///    ONLY that role's non-admin NAC permissions.
    pub async fn reactivate_tenant(
        _node: &Arc<EmbeddedNode>,
        node_admin_access: &ConfigAccess,
        nac_access: &ConfigAccess,
        node_did: &str,
        tenant_id: &str,
        tenant_doc_id: &str,
        candidate_members: &[(&str, TenantRole)],
    ) -> Result<String, TenantError> {
        let node_doc_id = find_node_doc_id(node_admin_access, node_did)
            .await?
            .ok_or_else(|| TenantError::NodeNotFound {
                node_did: node_did.to_owned(),
            })?;
        let registration_doc_id = match find_filed_doc_id(
            node_admin_access,
            "TenantRegistration",
            (&node_doc_id, node_did),
            tenant_id,
        )
        .await?
        {
            Some(existing) => existing,
            None => {
                let now = chrono::Utc::now().to_rfc3339();
                let reg_vars = serde_json::json!({
                    "input": {
                        "_nodeID": node_doc_id,
                        "tenant_id": tenant_id,
                        "node_did": node_did,
                        "tenant_doc_id": tenant_doc_id,
                        "status": "active",
                        "created_at": now,
                        "updated_at": now,
                    }
                });
                node_admin_access
                .transact_write("tenant_registration.reactivate", |txn| {
                    let vars = reg_vars.clone();
                    Box::pin(async move {
                        let created = txn
                            .execute_client_signed_create(
                                "mutation($input: TenantRegistrationMutationInputArg!) { create_TenantRegistration(input: $input) { _docID } }",
                                &vars,
                                gents_protocol::schemas::TENANT_REGISTRATION,
                            )
                            .await?;
                        let reg_id = crate::graphql::created_doc_id(&created, "TenantRegistration")
                            .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
                        Ok::<_, ConfigClientError>(reg_id)
                    })
                })
                .await?
            }
        };
        let live_rels = nac_access
            .list_document_relationships("Tenant", tenant_doc_id)
            .await?;
        for (member_did, role) in candidate_members {
            let member = parse_did(member_did)?;
            // Only restore NAC if the member STILL holds a live ACP membership
            // relation on `Tenant` (proving members revoked while suspended never
            // resurrect!).
            let still_member = live_rels.iter().any(|rel| {
                rel.subject == *member_did
                    && matches!(
                        rel.relation.as_str(),
                        "tenant_owner" | "administrator" | "member"
                    )
            });
            if still_member {
                grant_nac_permissions(nac_access, &member, role.nac_permissions()).await?;
            }
        }
        Ok(registration_doc_id)
    }

    /// Grant a tenant (`tenant_doc_id`) `uses` on a shared `InferenceBackendMetadata`
    /// document (`backend_doc_id`) via entity-set relations (`tenants#tenant_owner`,
    /// `tenants#administrator`, `tenants#member`) without granting any secret read.
    pub async fn grant_shared_backend_to_tenant(
        node_admin_access: &ConfigAccess,
        backend_doc_id: &str,
        tenant_doc_id: &str,
    ) -> Result<(), TenantError> {
        let backend_doc = backend_doc_id.to_owned();
        let tenant_doc = tenant_doc_id.to_owned();
        node_admin_access
            .transact_write("tenant.grant_shared_backend", |txn| {
                let backend_doc = backend_doc.clone();
                let tenant_doc = tenant_doc.clone();
                Box::pin(async move {
                    for relation in ["tenant_owner", "administrator", "member"] {
                        txn.add_entity_set_relationship(
                            "InferenceBackendMetadata",
                            &backend_doc,
                            "uses",
                            "tenants",
                            &tenant_doc,
                            relation,
                        )
                        .await?;
                    }
                    Ok::<(), ConfigClientError>(())
                })
            })
            .await?;
        Ok(())
    }

    /// Grant a specific actor (User or Agent DID) `uses` on a shared
    /// `InferenceBackendMetadata` document.
    pub async fn grant_shared_backend_to_actor(
        node_admin_access: &ConfigAccess,
        backend_doc_id: &str,
        actor_did: &str,
    ) -> Result<(), TenantError> {
        let actor = parse_did(actor_did)?;
        node_admin_access
            .add_actor_relationship("InferenceBackendMetadata", backend_doc_id, "uses", &actor)
            .await?;
        Ok(())
    }

    async fn has_any_active_tenant(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        actor_did: &str,
    ) -> Result<bool, TenantError> {
        let runtime = parse_did(node_did)?;
        let actor = parse_did(actor_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime.clone());
        let Some(node_doc_id) = find_node_doc_id(&runtime_access, node_did).await? else {
            return Ok(false);
        };
        let query = format!(
            r#"{{ TenantRegistration(filter: {{ _nodeID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }} }}) {{ tenant_doc_id }} }}"#,
            escape_graphql_string(&node_doc_id),
            escape_graphql_string(node_did),
        );
        let response = runtime_access.execute(&query).await?;
        let active_tenant_docs = graphql_rows_from_response(&response, "TenantRegistration")
            .into_iter()
            .filter_map(|row| {
                row.get("tenant_doc_id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        if active_tenant_docs.is_empty() {
            return Ok(false);
        }
        ConfigAccess::transact_local_readonly(
            node,
            Some(runtime),
            "tenant.actor_active_tenants_check",
            |txn| {
                let actor = actor.clone();
                let docs = active_tenant_docs.clone();
                Box::pin(async move {
                    let decisions = txn
                        .observe_document_access(
                            &actor,
                            "Tenant",
                            &docs,
                            defra_node::DocumentAccessMode::Named {
                                permission: "read".to_owned(),
                                node_permission: NodePermission::DocumentRead,
                            },
                        )
                        .await?;
                    Ok::<_, ConfigClientError>(decisions.into_iter().any(|decision| {
                        matches!(decision, defra_node::DocumentAccessDecision::Visible)
                    }))
                })
            },
        )
        .await
        .map_err(TenantError::from)
    }

    async fn suspend_actor_nac_if_no_active_tenants(
        node: &Arc<EmbeddedNode>,
        nac_access: &ConfigAccess,
        node_did: &str,
        actor_did: &str,
    ) -> Result<(), TenantError> {
        let is_node_tier = is_node_tier_actor(node, node_did, actor_did).await?;
        let has_active = has_any_active_tenant(node, node_did, actor_did).await?;
        let decision = decide_nac_suspension(false, is_node_tier, has_active);
        if !decision.graphql_read {
            let actor = parse_did(actor_did)?;
            for permission in SUSPENSION_REVOKED_NAC_PERMISSIONS {
                nac_access
                    .revoke_node_permission(&actor, *permission)
                    .await?;
            }
        }
        Ok(())
    }

    /// Observe a tenant's active registration, designated `tenants#mailbox_recipient`
    /// actors holding `tenants#read`, and active `tenants#tenant_owner` actors
    /// (`Identity.TenantMailbox.resolveMailboxRecipientFromAcp`).
    pub async fn observe_tenant_mailbox_candidates(
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        tenant_id: &str,
        caller_access: &ConfigAccess,
    ) -> Result<(bool, Vec<String>, Vec<String>), TenantError> {
        if !is_tenant_active(node, node_did, tenant_id).await? {
            return Ok((false, Vec::new(), Vec::new()));
        }
        let Some(tenant_doc_id) =
            find_tenant_doc_id(node, caller_access, node_did, tenant_id).await?
        else {
            return Ok((false, Vec::new(), Vec::new()));
        };
        let runtime = parse_did(node_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime);
        let rels = runtime_access
            .list_document_relationships("Tenant", &tenant_doc_id)
            .await?;
        let mut designated = Vec::new();
        let mut owners = Vec::new();
        for rel in rels {
            if rel.relation == "mailbox_recipient" {
                if actor_tenant_active(node, node_did, &rel.subject, Some(tenant_id)).await? {
                    designated.push(rel.subject);
                }
            } else if rel.relation == "tenant_owner" {
                owners.push(rel.subject);
            }
        }
        Ok((true, designated, owners))
    }

    /// Typed outcome of [`enroll_managed_tenant_agent_member`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ManagedAgentEnrollment {
        Enrolled { tenant_id: String },
        NotApplicable(&'static str),
    }

    /// Enroll a newly created, locally-derived managed tenant specialist `Agent` as
    /// `tenants#member` on its active `Tenant` using the hosting runtime custodian
    /// (`runtime.did()`).
    ///
    /// Verifies both that the `Agent` document is bound to an active `tenant_id`
    /// and that `agent_did` cryptographically derives from `runtime` and the
    /// stored `creation_nonce`, so only locally-provisioned managed agents (never
    /// external human DIDs) receive `tenants#member` membership through this path.
    pub async fn enroll_managed_tenant_agent_member(
        node: &Arc<EmbeddedNode>,
        runtime: &dyn crate::identity::NodeIdentity,
        agent_did: &str,
    ) -> Result<ManagedAgentEnrollment, TenantError> {
        if node
            .get_collection("Tenant")
            .map_err(|error| TenantError::Store(ConfigClientError::Node(Box::new(error))))?
            .is_none()
            || node
                .get_collection("Agent")
                .map_err(|error| TenantError::Store(ConfigClientError::Node(Box::new(error))))?
                .is_none()
        {
            return Ok(ManagedAgentEnrollment::NotApplicable(
                "tenant_schema_absent",
            ));
        }
        let Some(proof) = crate::identity::RuntimeAgentProof::of(runtime) else {
            return Ok(ManagedAgentEnrollment::NotApplicable(
                "non_deriving_runtime",
            ));
        };
        let node_did = runtime.did();
        let runtime_did = parse_did(node_did)?;
        let runtime_access = ConfigAccess::local_as(Arc::clone(node), runtime_did);
        let query = format!(
            r#"{{ Agent(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ tenant_id creation_nonce }} }}"#,
            escape_graphql_string(node_did),
            escape_graphql_string(agent_did),
        );
        let response = runtime_access.execute(&query).await?;
        let Some(row) = graphql_rows_from_response(&response, "Agent")
            .into_iter()
            .next()
        else {
            return Ok(ManagedAgentEnrollment::NotApplicable("agent_not_found"));
        };
        let Some(tenant_id) = row
            .get("tenant_id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(ManagedAgentEnrollment::NotApplicable("node_tier_agent"));
        };
        let Some(creation_nonce) = row
            .get("creation_nonce")
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(ManagedAgentEnrollment::NotApplicable(
                "missing_creation_nonce",
            ));
        };
        let binding = gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: agent_did.to_owned(),
            creation_nonce: creation_nonce.to_owned(),
        };
        if !proof.derives(&binding) {
            return Ok(ManagedAgentEnrollment::NotApplicable(
                "unmanaged_agent_identity",
            ));
        }
        if !is_tenant_active(node, node_did, tenant_id).await? {
            return Err(TenantError::TenantSuspended {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            });
        }
        let tenant_doc_id = find_tenant_doc_id(node, &runtime_access, node_did, tenant_id)
            .await?
            .ok_or_else(|| TenantError::TenantNotFound {
                node_did: node_did.to_owned(),
                tenant_id: tenant_id.to_owned(),
            })?;
        let member_did = parse_did(agent_did)?;
        runtime_access
            .add_actor_relationship("Tenant", &tenant_doc_id, "member", &member_did)
            .await?;
        Ok(ManagedAgentEnrollment::Enrolled {
            tenant_id: tenant_id.to_owned(),
        })
    }
}

#[cfg(feature = "embedded-node")]
pub use embedded_tenant::{
    actor_holds_node_update, actor_holds_shared_backend_use, actor_tenant_active,
    agent_dispatch_tenant_active, enroll_managed_tenant_agent_member, enroll_tenant_member,
    enroll_tenant_member_receipt, grant_shared_backend_to_actor, grant_shared_backend_to_tenant,
    is_node_tier_actor, is_tenant_active, observe_tenant_mailbox_candidates, reactivate_tenant,
    resolve_actor_tenants, resolve_agent_tenant_binding, resolve_agent_tier, revoke_tenant_member,
    revoke_tenant_member_receipt, suspend_tenant, AgentTenantTier, ManagedAgentEnrollment,
    TenantEnrollmentReceipt,
};

#[cfg(feature = "embedded-node")]
async fn grant_nac_permissions(
    nac_access: &ConfigAccess,
    subject: &Did,
    permissions: &[NodePermission],
) -> Result<(), TenantError> {
    for permission in permissions {
        nac_access
            .grant_node_permission(subject, *permission)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod conformance {
    use super::{decide_nac_suspension, derived_tenant_enrollment_tuples, UserEnrollmentRole};

    #[test]
    fn nac_suspension_decision_matches_lean() {
        use gents_lean_vocab::families::conformance_multi_tenant_access_decide_nac_suspension as fam;
        fam::replay(|input: &fam::Input| {
            let outcome =
                decide_nac_suspension(input.is_admin, input.is_node_tier, input.has_active_tenant);
            fam::NacSuspensionOutcome {
                graphql_read: outcome.graphql_read,
                graphql_write: outcome.graphql_write,
                sse_remains_open: outcome.sse_remains_open,
            }
        });
    }

    #[test]
    fn derived_tenant_enrollment_role_summary_matches_lean() {
        use gents_lean_vocab::families::conformance_multi_tenant_enrollment_derived_role_summary as fam;
        fam::replay(|input: &fam::Input<UserEnrollmentRole>| {
            let summary = derived_tenant_enrollment_tuples(input.role);
            fam::DerivedRoleSummary {
                acp_relation: summary.acp_relation.to_owned(),
                grants_node_admin: summary.grants_node_admin,
                grants_tenant_administrator: summary.grants_tenant_administrator,
                grants_bypass_dac: summary.grants_bypass_dac,
                nac_permissions: summary.nac_permissions,
            }
        });
    }

    #[test]
    fn validate_tenant_id_rejects_empty_and_scoped_delimiter() {
        use super::{validate_tenant_id, TenantError};

        assert!(matches!(
            validate_tenant_id(""),
            Err(TenantError::EmptyTenantId)
        ));
        assert!(matches!(
            validate_tenant_id("   "),
            Err(TenantError::EmptyTenantId)
        ));
        assert!(matches!(
            validate_tenant_id("tenant::nested"),
            Err(TenantError::InvalidTenantId { .. })
        ));
        assert!(validate_tenant_id("tenant-a").is_ok());
    }
}
