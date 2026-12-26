use acp::nac::NodePermission;

/// Native schema-change NAC permissions forbidden for any tenant-bounded agent
/// (`SelfConfig.TenantToolsCeiling.tenant_projection_matches_configuration_owner_and_grants_no_schema_change`).
pub const TENANT_FORBIDDEN_SCHEMA_PERMISSIONS: &[NodePermission] = &[
    NodePermission::CollectionPatch,
    NodePermission::CollectionTruncate,
    NodePermission::MigrationSet,
    NodePermission::ViewAdd,
    NodePermission::LensCreate,
];

/// Whether an `Agent` document is tenant-bounded for native DefraDB permission
/// projection (`SelfConfig.TenantToolsCeiling.projectNativeToolPermissions`):
/// any agent bound to a non-empty `tenant_id` without immutable
/// `provisioned_as_node_admin = true` is clamped to the tenant ceiling.
pub fn is_tenant_bounded_agent_row(value: &serde_json::Value) -> bool {
    let has_tenant = value
        .get("tenant_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|t| !t.is_empty());
    let admin_provisioned = value
        .get("provisioned_as_node_admin")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    has_tenant && !admin_provisioned
}

/// Whether one projected tool operation is admissible for a tenant-bounded agent.
pub fn tenant_bounded_operation_allowed(
    operation: &super::projection_policy::ProjectedOperationSource,
) -> bool {
    if TENANT_FORBIDDEN_SCHEMA_PERMISSIONS.contains(&operation.permission) {
        return false;
    }
    !matches!(
        operation.purpose,
        "schema"
            | "pack-install"
            | "p2p-pairing"
            | "self-config:node"
            | "self-config:backend"
            | "self-config:profile"
            | "self-config:mcp-service"
            | "self-config-node"
            | "self-config-backend"
            | "self-config-profile"
            | "self-config-mcp_service"
    )
}
