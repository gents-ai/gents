use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::UpgradePlan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataTransform {
    ExtractInlineAttachments,
    ExternalImportCursorResourceMove,
    RetireMailboxItem,
    PolicyBundleRebuild,
}

pub fn plan_data_transforms(plan: &UpgradePlan) -> Vec<DataTransform> {
    let mut transforms = Vec::new();
    if plan.rewrites_inline_blobs_to_refs {
        transforms.push(DataTransform::ExtractInlineAttachments);
    }
    if plan.moves_external_import_cursor {
        transforms.push(DataTransform::ExternalImportCursorResourceMove);
    }
    if plan.drops_retired_collections {
        transforms.push(DataTransform::RetireMailboxItem);
    }
    if plan.policy_plan.rebuild_staged_store {
        transforms.push(DataTransform::PolicyBundleRebuild);
    }
    transforms
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestLifecycle {
    WorkspaceBindingPending,
    Pending,
    Claimed,
    Processing,
    WaitingForBackend,
    ResumingBackend,
    Completed,
    Failed,
    Superseded,
    Dead,
    Interrupted,
}

impl RequestLifecycle {
    pub fn parse_wire(raw: &str) -> Option<Self> {
        match raw {
            "workspace_binding_pending" => Some(Self::WorkspaceBindingPending),
            "pending" => Some(Self::Pending),
            "claimed" => Some(Self::Claimed),
            "processing" => Some(Self::Processing),
            "waiting_for_backend" => Some(Self::WaitingForBackend),
            "resuming_backend" => Some(Self::ResumingBackend),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "superseded" => Some(Self::Superseded),
            "dead" => Some(Self::Dead),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    pub fn as_wire(self) -> &'static str {
        match self {
            Self::WorkspaceBindingPending => "workspace_binding_pending",
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Processing => "processing",
            Self::WaitingForBackend => "waiting_for_backend",
            Self::ResumingBackend => "resuming_backend",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Superseded => "superseded",
            Self::Dead => "dead",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedRequest {
    pub lifecycle: RequestLifecycle,
    pub mutated: bool,
    pub cleared_lease: bool,
}

pub fn normalize_in_flight_request(state: RequestLifecycle) -> NormalizedRequest {
    match state {
        RequestLifecycle::WorkspaceBindingPending | RequestLifecycle::Pending => {
            NormalizedRequest {
                lifecycle: RequestLifecycle::Pending,
                mutated: true,
                cleared_lease: true,
            }
        }
        RequestLifecycle::Claimed
        | RequestLifecycle::Processing
        | RequestLifecycle::WaitingForBackend
        | RequestLifecycle::ResumingBackend => NormalizedRequest {
            lifecycle: RequestLifecycle::Interrupted,
            mutated: true,
            cleared_lease: true,
        },
        RequestLifecycle::Completed
        | RequestLifecycle::Failed
        | RequestLifecycle::Superseded
        | RequestLifecycle::Dead
        | RequestLifecycle::Interrupted => NormalizedRequest {
            lifecycle: state,
            mutated: false,
            cleared_lease: false,
        },
    }
}

pub fn normalize_request_row(fields: &mut Map<String, Value>) {
    let Some(raw) = fields.get("lifecycle_state").and_then(Value::as_str) else {
        return;
    };
    let Some(state) = RequestLifecycle::parse_wire(raw) else {
        return;
    };
    let normalized = normalize_in_flight_request(state);
    if normalized.cleared_lease {
        fields.insert(
            "lifecycle_state".to_owned(),
            Value::String(normalized.lifecycle.as_wire().to_owned()),
        );
        fields.insert("execution_generation".to_owned(), Value::Null);
        fields.insert("execution_lease_expires_at".to_owned(), Value::Null);
        fields.insert("execution_lease_secs".to_owned(), Value::Null);
        fields.insert("workspace_binding_revision".to_owned(), Value::Null);
    }
}
