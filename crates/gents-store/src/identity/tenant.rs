use std::sync::Arc;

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantDerivedRoleSummary {
    pub acp_relation: &'static str,
    pub grants_node_admin: bool,
    pub grants_tenant_administrator: bool,
    pub grants_bypass_dac: bool,
    pub nac_permissions: Vec<String>,
}

/// Derive the exact ACP relation and NAC permission bundle for a tenant user
/// enrollment role (Lean `Identity.TenantEnrollment.derivedTuples`).
pub fn derived_tenant_enrollment_tuples(role: UserEnrollmentRole) -> TenantDerivedRoleSummary {
    let nac_permissions = TENANT_MEMBER_NAC_PERMISSIONS
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect::<Vec<_>>();
    TenantDerivedRoleSummary {
        acp_relation: role.acp_relation_name(),
        grants_node_admin: false,
        grants_tenant_administrator: false,
        grants_bypass_dac: false,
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

fn parse_did(did: &str) -> Result<Did, TenantError> {
    Did::new(did).map_err(|err| TenantError::InvalidDid {
        did: did.to_owned(),
        reason: err.to_string(),
    })
}

async fn find_node_doc_id(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Option<String>, TenantError> {
    let query = format!(
        r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
        escape_graphql_string(node_did)
    );
    let response = access.execute(&query).await?;
    Ok(graphql_rows_from_response(&response, "Node")
        .first()
        .and_then(|row| row.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

async fn find_tenant_doc_id(
    access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
) -> Result<Option<String>, TenantError> {
    let query = format!(
        r#"{{ Tenant(filter: {{ node_did: {{ _eq: "{}" }}, tenant_id: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(tenant_id),
    );
    let response = access.execute(&query).await?;
    Ok(graphql_rows_from_response(&response, "Tenant")
        .first()
        .and_then(|row| row.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

async fn find_registration_doc_id(
    access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
) -> Result<Option<String>, TenantError> {
    let query = format!(
        r#"{{ TenantRegistration(filter: {{ node_did: {{ _eq: "{}" }}, tenant_id: {{ _eq: "{}" }} }}, limit: 1) {{ _docID status }} }}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(tenant_id),
    );
    let response = access.execute(&query).await?;
    Ok(graphql_rows_from_response(&response, "TenantRegistration")
        .first()
        .and_then(|row| row.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

/// Create a `Tenant` + active `TenantRegistration` on `node_did`, linking both
/// to the hosting `Node`, granting `tenants#tenant_owner` to `owner_did`, and
/// granting non-admin `TENANT_MEMBER_NAC_PERMISSIONS` to `owner_did` (never
/// `nodes#administrator`, never `bypass-dac`).
///
/// The `Tenant` document itself is created under a one-time ephemeral custodian
/// DID (`Identity.Tenant` `custodian:<tenant_id>`) whose temporary NAC grants
/// are immediately revoked and whose key is discarded, so `node_admin` holds
/// ZERO ambient native DefraDB document ownership over any tenant's data while
/// retaining full `TenantRegistration` control for suspension/reactivation.
pub async fn create_tenant(
    node_admin_access: &ConfigAccess,
    nac_access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
    display_name: &str,
    owner_did: &str,
    default_tenant: bool,
) -> Result<CreatedTenant, TenantError> {
    if tenant_id.trim().is_empty() {
        return Err(TenantError::EmptyTenantId);
    }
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
            let node_doc = node_doc_id.clone();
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
                txn.add_resource_relationship("Tenant", &doc_id, "parent", "nodes", &node_doc)
                    .await?;
                txn.add_actor_relationship("Tenant", &doc_id, "tenant_owner", &owner)
                    .await?;
                Ok::<_, ConfigClientError>(doc_id)
            })
        })
        .await?;

    let reg_vars = serde_json::json!({
        "input": {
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
            let node_doc = node_doc_id.clone();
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
                txn.add_resource_relationship(
                    "TenantRegistration",
                    &reg_id,
                    "parent",
                    "nodes",
                    &node_doc,
                )
                .await?;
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

/// Ensure a default `Tenant` (`tenant_id = "default"`) exists on a single-user
/// home, returning its IDs if already present or creating it atomically.
pub async fn ensure_default_tenant(
    node_admin_access: &ConfigAccess,
    nac_access: &ConfigAccess,
    node_did: &str,
    owner_did: &str,
) -> Result<CreatedTenant, TenantError> {
    const DEFAULT_TENANT_NAME: &str = "default";
    if let (Some(tenant_doc_id), Some(registration_doc_id)) = (
        find_tenant_doc_id(node_admin_access, node_did, DEFAULT_TENANT_NAME).await?,
        find_registration_doc_id(node_admin_access, node_did, DEFAULT_TENANT_NAME).await?,
    ) {
        return Ok(CreatedTenant {
            tenant_id: DEFAULT_TENANT_NAME.to_owned(),
            tenant_doc_id,
            registration_doc_id,
        });
    }
    create_tenant(
        node_admin_access,
        nac_access,
        node_did,
        DEFAULT_TENANT_NAME,
        "Default",
        owner_did,
        true,
    )
    .await
}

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
    let reg = find_registration_doc_id(&runtime_access, node_did, tenant_id).await?;
    Ok(reg.is_some())
}

/// List all `tenant_id`s visible to `actor_did` on `node_did`
/// (Lean `Identity.Tenant.actorTenants`).
pub async fn resolve_actor_tenants(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    actor_did: &str,
) -> Result<Vec<String>, TenantError> {
    let actor = parse_did(actor_did)?;
    let actor_access = ConfigAccess::local_as(Arc::clone(node), actor);
    let query = format!(
        r#"{{ Tenant(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ tenant_id }} }}"#,
        escape_graphql_string(node_did)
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
            Ok(find_tenant_doc_id(&actor_access, node_did, tenant_id)
                .await?
                .is_some())
        }
        None => is_node_tier_actor(node, node_did, actor_did).await,
    }
}

/// Whether `actor_did` holds `Node#read` on `node_did`
/// (Lean `Identity.Tenant.isNodeTierActor`).
pub async fn is_node_tier_actor(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    actor_did: &str,
) -> Result<bool, TenantError> {
    let actor = parse_did(actor_did)?;
    let actor_access = ConfigAccess::local_as(Arc::clone(node), actor);
    Ok(find_node_doc_id(&actor_access, node_did).await?.is_some())
}

/// Resolve an `Agent`'s stored `(tenant_id, provisioned_as_node_admin)` metadata
/// from DefraDB under `actor_access` (or runtime access).
pub async fn resolve_agent_tenant_binding(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    agent_did: &str,
) -> Result<(Option<String>, bool), TenantError> {
    let actor = parse_did(agent_did)?;
    let access = ConfigAccess::local_as(Arc::clone(node), actor);
    let query = format!(
        r#"{{ Agent(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ tenant_id provisioned_as_node_admin }} }}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(agent_did),
    );
    let response = access.execute(&query).await?;
    let Some(row) = graphql_rows_from_response(&response, "Agent")
        .into_iter()
        .next()
    else {
        return Ok((None, false));
    };
    let tenant_id = row
        .get("tenant_id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let provisioned_as_node_admin = row
        .get("provisioned_as_node_admin")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok((tenant_id, provisioned_as_node_admin))
}

/// Check whether an `Agent` (or its bound tenant) is active for inference /
/// automation dispatch on `node_did`. Agents with an explicit non-empty
/// `tenant_id` MUST belong to an actively registered tenant.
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
    let (tenant_id, _) = resolve_agent_tenant_binding(node, node_did, agent_did).await?;
    match tenant_id.as_deref() {
        Some(tid) => actor_tenant_active(node, node_did, agent_did, Some(tid)).await,
        None => {
            let tenants = resolve_actor_tenants(node, node_did, agent_did).await?;
            if tenants.is_empty() {
                return Ok(true);
            }
            for tid in &tenants {
                if is_tenant_active(node, node_did, tid).await? {
                    return Ok(true);
                }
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
    let tenant_doc_id = find_tenant_doc_id(approver_access, node_did, tenant_id)
        .await?
        .ok_or_else(|| TenantError::TenantNotFound {
            node_did: node_did.to_owned(),
            tenant_id: tenant_id.to_owned(),
        })?;
    let existing = approver_access
        .list_document_relationships("Tenant", &tenant_doc_id)
        .await?;
    let had_preexisting_relation = existing
        .iter()
        .any(|edge| edge.relation == role.acp_relation_name() && edge.subject == member_did);
    if !had_preexisting_relation {
        approver_access
            .add_actor_relationship("Tenant", &tenant_doc_id, role.acp_relation_name(), &member)
            .await?;
    }
    grant_nac_permissions(nac_access, &member, TENANT_MEMBER_NAC_PERMISSIONS).await?;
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
    let tenant_doc_id = find_tenant_doc_id(approver_access, node_did, tenant_id)
        .await?
        .ok_or_else(|| TenantError::TenantNotFound {
            node_did: node_did.to_owned(),
            tenant_id: tenant_id.to_owned(),
        })?;
    approver_access
        .add_actor_relationship("Tenant", &tenant_doc_id, role.acp_relation_name(), &member)
        .await?;
    grant_nac_permissions(nac_access, &member, TENANT_MEMBER_NAC_PERMISSIONS).await?;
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
    let tenant_doc_id = find_tenant_doc_id(approver_access, node_did, tenant_id)
        .await?
        .ok_or_else(|| TenantError::TenantNotFound {
            node_did: node_did.to_owned(),
            tenant_id: tenant_id.to_owned(),
        })?;
    approver_access
        .delete_actor_relationship("Tenant", &tenant_doc_id, role.acp_relation_name(), &member)
        .await?;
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
    if let Some(reg_doc_id) =
        find_registration_doc_id(node_admin_access, node_did, tenant_id).await?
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
    for member_did in member_dids {
        suspend_actor_nac_if_no_active_tenants(node, nac_access, node_did, member_did).await?;
    }
    Ok(())
}

/// Reactivate a suspended `tenant_id` (`Identity.Tenant.reactivateTenantNac`):
/// 1. Restores `TenantRegistration` (`status = "active"`).
/// 2. For each `(member_did, role)` that STILL holds a live ACP membership on
///    `Tenant` (never resurrecting a member revoked while suspended!), restores
///    ONLY that role's non-admin NAC permissions.
pub async fn reactivate_tenant(
    node: &Arc<EmbeddedNode>,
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
    let registration_doc_id = match find_registration_doc_id(node_admin_access, node_did, tenant_id)
        .await?
    {
        Some(existing) => existing,
        None => {
            let now = chrono::Utc::now().to_rfc3339();
            let reg_vars = serde_json::json!({
                "input": {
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
                    let node_doc = node_doc_id.clone();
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
                        txn.add_resource_relationship(
                            "TenantRegistration",
                            &reg_id,
                            "parent",
                            "nodes",
                            &node_doc,
                        )
                        .await?;
                        Ok::<_, ConfigClientError>(reg_id)
                    })
                })
                .await?
        }
    };
    let custodian_context =
        defra_core::RequestContext::default().with_identity(Some(node_did.to_owned()));
    let live_rels = crate::node_scope::ContextCalls::list_dac_relationships_as(
        node.as_ref(),
        &custodian_context,
        "Tenant",
        tenant_doc_id,
    )
    .await
    .map_err(|err| TenantError::Payload(err.to_string()))?;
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
    let tenants = resolve_actor_tenants(node, node_did, actor_did).await?;
    for tenant_id in tenants {
        if is_tenant_active(node, node_did, &tenant_id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn suspend_actor_nac_if_no_active_tenants(
    node: &Arc<EmbeddedNode>,
    nac_access: &ConfigAccess,
    node_did: &str,
    actor_did: &str,
) -> Result<(), TenantError> {
    let is_node_tier = is_node_tier_actor(node, node_did, actor_did)
        .await
        .unwrap_or(false);
    let has_active = has_any_active_tenant(node, node_did, actor_did)
        .await
        .unwrap_or(false);
    let decision = decide_nac_suspension(false, is_node_tier, has_active);
    if !decision.graphql_read {
        let actor = parse_did(actor_did)?;
        for permission in SUSPENSION_REVOKED_NAC_PERMISSIONS {
            let _ = nac_access.revoke_node_permission(&actor, *permission).await;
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
    let Some(tenant_doc_id) = find_tenant_doc_id(caller_access, node_did, tenant_id).await? else {
        return Ok((false, Vec::new(), Vec::new()));
    };
    let doc_id_for_txn = tenant_doc_id.clone();
    let caller_did = caller_access
        .actor_did()
        .as_deref()
        .map(parse_did)
        .transpose()?;
    let owner =
        ConfigAccess::transact_local_readonly(node, caller_did, "tenant.mailbox_owner", |txn| {
            let doc_id = doc_id_for_txn.clone();
            Box::pin(async move {
                let owners = txn
                    .document_owners("Tenant", std::slice::from_ref(&doc_id))
                    .await?;
                Ok::<_, ConfigClientError>(
                    owners
                        .into_iter()
                        .find(|observed| observed.doc_id == doc_id && observed.visible)
                        .and_then(|observed| observed.owner),
                )
            })
        })
        .await?;
    let Some(owner_did) = owner else {
        return Ok((false, Vec::new(), Vec::new()));
    };
    let context = defra_core::RequestContext::default().with_identity(Some(owner_did.to_string()));
    let rels = crate::node_scope::ContextCalls::list_dac_relationships_as(
        node.as_ref(),
        &context,
        "Tenant",
        &tenant_doc_id,
    )
    .await
    .map_err(|err| TenantError::Payload(err.to_string()))?;
    let mut designated = Vec::new();
    let mut owners = Vec::new();
    for rel in rels {
        if rel.relation == "mailbox_recipient" {
            if actor_tenant_active(node, node_did, &rel.subject, Some(tenant_id))
                .await
                .unwrap_or(false)
            {
                designated.push(rel.subject);
            }
        } else if rel.relation == "tenant_owner" {
            owners.push(rel.subject);
        }
    }
    Ok((true, designated, owners))
}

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
}
