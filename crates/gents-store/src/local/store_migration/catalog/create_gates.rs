use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentField {
    NodeId,
    OwningTenantId,
    AgentId,
    FiledUnderId,
    RequestId,
    ControlId,
    WorkspaceId,
    QuestionId,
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
            Self::QuestionId => "_questionID",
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
            Self::QuestionId => "questions",
        }
    }

    pub fn for_parent_resource(parent_resource: &str) -> Option<Self> {
        match parent_resource {
            "nodes" => Some(Self::NodeId),
            "tenants" => Some(Self::OwningTenantId),
            "agents" => Some(Self::AgentId),
            "sessions" => Some(Self::FiledUnderId),
            "delivered_requests" => Some(Self::RequestId),
            "goal_controls" => Some(Self::ControlId),
            "source_workspaces" => Some(Self::WorkspaceId),
            "questions" => Some(Self::QuestionId),
            _ => None,
        }
    }

    pub fn parent_stage(self) -> MigrationStage {
        match self {
            Self::NodeId | Self::QuestionId => MigrationStage::Stage0Roots,
            Self::OwningTenantId | Self::AgentId | Self::WorkspaceId => {
                MigrationStage::Stage1NodeChildren
            }
            Self::FiledUnderId => MigrationStage::Stage2ScopedChildren,
            Self::RequestId | Self::ControlId => MigrationStage::Stage3SessionChildren,
        }
    }

    fn child_stage(self) -> MigrationStage {
        match self.parent_stage() {
            MigrationStage::Stage0Roots => MigrationStage::Stage1NodeChildren,
            MigrationStage::Stage1NodeChildren => MigrationStage::Stage2ScopedChildren,
            MigrationStage::Stage2ScopedChildren => MigrationStage::Stage3SessionChildren,
            MigrationStage::Stage3SessionChildren | MigrationStage::Stage4LeafChildren => {
                MigrationStage::Stage4LeafChildren
            }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatedResourceSpec {
    pub resource: String,
    pub parent_field: ParentField,
    pub policy_relation: String,
    pub parent_resource: String,
    pub required_permission: String,
    pub stage: MigrationStage,
}

pub fn gated_resource_spec(resource_name: &str) -> Option<GatedResourceSpec> {
    let parsed =
        acp::policy_yaml::parse_policy_yaml(gents_protocol::schemas::AGENT_OWNERSHIP_POLICY)
            .ok()?;
    let resource = parsed
        .resources
        .into_iter()
        .find(|r| r.name == resource_name)?;
    let create_expr = resource.collection_create()?.trim();
    if create_expr == "*" {
        return None;
    }
    let (rel_name, required_perm) = create_expr.split_once("->")?;
    let parent_res = resource
        .relations
        .iter()
        .find(|r| r.name == rel_name)
        .and_then(|r| r.types.first())
        .map(String::as_str)?;
    let parent_field = ParentField::for_parent_resource(parent_res)?;
    Some(GatedResourceSpec {
        resource: resource.name.clone(),
        parent_field,
        policy_relation: rel_name.to_owned(),
        parent_resource: parent_res.to_owned(),
        required_permission: required_perm.to_owned(),
        stage: parent_field.child_stage(),
    })
}

pub fn resource_stage(resource: &str) -> Option<MigrationStage> {
    if let Some(spec) = gated_resource_spec(resource) {
        return Some(spec.stage);
    }
    match resource {
        "nodes" | "device_groups" | "questions" => Some(MigrationStage::Stage0Roots),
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
            doc_map.get(&(spec.parent_resource.clone(), old_parent_id.to_owned()))
        else {
            return Ok(CreateGateVerdict::RefuseOrphanParent);
        };
        if !acp
            .is_doc_registered(policy_id, &spec.parent_resource, target_parent_id)
            .await?
        {
            return Ok(CreateGateVerdict::RefuseOrphanParent);
        }
        let allowed = acp
            .check_named_permission(
                actor,
                &spec.required_permission,
                policy_id,
                &spec.parent_resource,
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
