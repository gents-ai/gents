use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentField {
    NodeId,
    OwningTenantId,
    AgentId,
    FiledUnderId,
    RequestId,
    ControlId,
    WorkspaceId,
}

impl ParentField {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::NodeId => "_nodeID",
            Self::OwningTenantId => "_owning_tenantID",
            Self::AgentId => "_agentID",
            Self::FiledUnderId => "_filed_underID",
            Self::RequestId => "_requestID",
            Self::ControlId => "_controlID",
            Self::WorkspaceId => "_workspaceID",
        }
    }

    pub fn expected_parent_resource(self) -> &'static str {
        match self {
            Self::NodeId => "nodes",
            Self::OwningTenantId => "tenants",
            Self::AgentId => "agents",
            Self::FiledUnderId => "sessions",
            Self::RequestId => "delivered_requests",
            Self::ControlId => "goal_controls",
            Self::WorkspaceId => "source_workspaces",
        }
    }

    pub fn parent_stage(self) -> MigrationStage {
        match self {
            Self::NodeId => MigrationStage::Stage0Roots,
            Self::OwningTenantId | Self::AgentId | Self::WorkspaceId => {
                MigrationStage::Stage1NodeChildren
            }
            Self::FiledUnderId => MigrationStage::Stage2ScopedChildren,
            Self::RequestId | Self::ControlId => MigrationStage::Stage3SessionChildren,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStage {
    Stage0Roots,
    Stage1NodeChildren,
    Stage2ScopedChildren,
    Stage3SessionChildren,
    Stage4LeafChildren,
}

impl MigrationStage {
    pub fn rank(self) -> u64 {
        match self {
            Self::Stage0Roots => 0,
            Self::Stage1NodeChildren => 1,
            Self::Stage2ScopedChildren => 2,
            Self::Stage3SessionChildren => 3,
            Self::Stage4LeafChildren => 4,
        }
    }
}

pub fn parent_field_precedes_stage(field: ParentField, child_stage: MigrationStage) -> bool {
    field.parent_stage().rank() < child_stage.rank()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatedResourceSpec {
    pub resource: &'static str,
    pub parent_field: ParentField,
    pub policy_relation: &'static str,
    pub parent_resource: &'static str,
    pub required_permission: &'static str,
    pub stage: MigrationStage,
}

pub const RC9_GATED_RESOURCES: &[GatedResourceSpec] = &[
    GatedResourceSpec {
        resource: "tenants",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "create_tenant",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "tenant_registrations",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "update",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "shared_inference_backends",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "update",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "secret_configuration",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "update",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "command_task_runs",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "update",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "owed_deliveries",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "attest",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "source_receipts",
        parent_field: ParentField::NodeId,
        policy_relation: "parent",
        parent_resource: "nodes",
        required_permission: "attest",
        stage: MigrationStage::Stage1NodeChildren,
    },
    GatedResourceSpec {
        resource: "tenant_secret_configuration",
        parent_field: ParentField::OwningTenantId,
        policy_relation: "parent",
        parent_resource: "tenants",
        required_permission: "delete",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "source_files",
        parent_field: ParentField::WorkspaceId,
        policy_relation: "parent",
        parent_resource: "source_workspaces",
        required_permission: "update",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "sessions",
        parent_field: ParentField::AgentId,
        policy_relation: "parent",
        parent_resource: "agents",
        required_permission: "invoke",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "goal_policies",
        parent_field: ParentField::AgentId,
        policy_relation: "parent",
        parent_resource: "agents",
        required_permission: "session_admin",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "agent_children",
        parent_field: ParentField::AgentId,
        policy_relation: "parent",
        parent_resource: "agents",
        required_permission: "memory_write",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "agent_memory",
        parent_field: ParentField::AgentId,
        policy_relation: "parent",
        parent_resource: "agents",
        required_permission: "memory_write",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "agent_memory_facts",
        parent_field: ParentField::AgentId,
        policy_relation: "parent",
        parent_resource: "agents",
        required_permission: "memory_write",
        stage: MigrationStage::Stage2ScopedChildren,
    },
    GatedResourceSpec {
        resource: "session_access_grants",
        parent_field: ParentField::FiledUnderId,
        policy_relation: "session",
        parent_resource: "sessions",
        required_permission: "manage_access",
        stage: MigrationStage::Stage3SessionChildren,
    },
    GatedResourceSpec {
        resource: "delivered_requests",
        parent_field: ParentField::FiledUnderId,
        policy_relation: "session",
        parent_resource: "sessions",
        required_permission: "deliver",
        stage: MigrationStage::Stage3SessionChildren,
    },
    GatedResourceSpec {
        resource: "session_interrupts",
        parent_field: ParentField::FiledUnderId,
        policy_relation: "parent",
        parent_resource: "sessions",
        required_permission: "interrupt",
        stage: MigrationStage::Stage3SessionChildren,
    },
    GatedResourceSpec {
        resource: "goal_controls",
        parent_field: ParentField::FiledUnderId,
        policy_relation: "parent",
        parent_resource: "sessions",
        required_permission: "update",
        stage: MigrationStage::Stage3SessionChildren,
    },
    GatedResourceSpec {
        resource: "children",
        parent_field: ParentField::FiledUnderId,
        policy_relation: "parent",
        parent_resource: "sessions",
        required_permission: "update",
        stage: MigrationStage::Stage3SessionChildren,
    },
    GatedResourceSpec {
        resource: "goal_receipts",
        parent_field: ParentField::ControlId,
        policy_relation: "parent",
        parent_resource: "goal_controls",
        required_permission: "update",
        stage: MigrationStage::Stage4LeafChildren,
    },
];

pub fn gated_resource_spec(resource: &str) -> Option<&'static GatedResourceSpec> {
    RC9_GATED_RESOURCES
        .iter()
        .find(|spec| spec.resource == resource)
}

pub fn resource_stage(resource: &str) -> Option<MigrationStage> {
    if let Some(spec) = gated_resource_spec(resource) {
        return Some(spec.stage);
    }
    match resource {
        "nodes" | "device_groups" => Some(MigrationStage::Stage0Roots),
        "agents"
        | "source_workspaces"
        | "configuration"
        | "default_agent_selections"
        | "workspace_roots"
        | "operations"
        | "application_pairings"
        | "pairing_observations"
        | "discovery"
        | "scoped_discovery"
        | "enrollment_records" => Some(MigrationStage::Stage1NodeChildren),
        "workspaces"
        | "tenant_default_agent_selections"
        | "tenant_configuration"
        | "tenant_pack_approvals"
        | "tenant_workspace_roots"
        | "tenant_source_workspaces"
        | "tenant_agents" => Some(MigrationStage::Stage2ScopedChildren),
        "workspace_children" => Some(MigrationStage::Stage3SessionChildren),
        "request_retry_budgets" => Some(MigrationStage::Stage4LeafChildren),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreateGateVerdict {
    AdmitRoot,
    AdmitGated,
    AdmitSignedParented,
    RefuseUnknownResource,
    RefuseMissingParentLink,
    RefuseParentFieldMismatch,
    RefuseOrphanParent,
    RefuseStageOrderViolation,
    RefuseCreateGateDenied,
}

impl CreateGateVerdict {
    pub fn admitted(self) -> bool {
        matches!(
            self,
            Self::AdmitRoot | Self::AdmitGated | Self::AdmitSignedParented
        )
    }
}

pub async fn check_migrated_create(
    acp: &dyn acp::DocumentACP,
    policy_id: &str,
    doc_map: &RapidHashMap<(String, String), String>,
    actor: &identity::Did,
    resource: &str,
    parent_link: Option<(ParentField, &str)>,
) -> acp::Result<CreateGateVerdict> {
    let Some(child_stage) = resource_stage(resource) else {
        return Ok(CreateGateVerdict::RefuseUnknownResource);
    };
    if let Some(spec) = gated_resource_spec(resource) {
        let Some((field, old_parent_id)) = parent_link else {
            return Ok(CreateGateVerdict::RefuseMissingParentLink);
        };
        if field != spec.parent_field {
            return Ok(CreateGateVerdict::RefuseParentFieldMismatch);
        }
        if !parent_field_precedes_stage(field, child_stage) {
            return Ok(CreateGateVerdict::RefuseStageOrderViolation);
        }
        let Some(target_parent_id) =
            doc_map.get(&(spec.parent_resource.to_owned(), old_parent_id.to_owned()))
        else {
            return Ok(CreateGateVerdict::RefuseOrphanParent);
        };
        if !acp
            .is_doc_registered(policy_id, spec.parent_resource, target_parent_id)
            .await?
        {
            return Ok(CreateGateVerdict::RefuseOrphanParent);
        }
        let allowed = acp
            .check_named_permission(
                actor,
                spec.required_permission,
                policy_id,
                spec.parent_resource,
                target_parent_id,
            )
            .await?;
        return Ok(if allowed {
            CreateGateVerdict::AdmitGated
        } else {
            CreateGateVerdict::RefuseCreateGateDenied
        });
    }
    if resource == "request_retry_budgets" {
        let Some((field, old_parent_id)) = parent_link else {
            return Ok(CreateGateVerdict::RefuseMissingParentLink);
        };
        if field != ParentField::RequestId {
            return Ok(CreateGateVerdict::RefuseParentFieldMismatch);
        }
        if !parent_field_precedes_stage(field, child_stage) {
            return Ok(CreateGateVerdict::RefuseStageOrderViolation);
        }
        let Some(target_parent_id) =
            doc_map.get(&("delivered_requests".to_owned(), old_parent_id.to_owned()))
        else {
            return Ok(CreateGateVerdict::RefuseOrphanParent);
        };
        let exists = acp
            .is_doc_registered(policy_id, "delivered_requests", target_parent_id)
            .await?;
        return Ok(if exists {
            CreateGateVerdict::AdmitSignedParented
        } else {
            CreateGateVerdict::RefuseOrphanParent
        });
    }
    Ok(CreateGateVerdict::AdmitRoot)
}
