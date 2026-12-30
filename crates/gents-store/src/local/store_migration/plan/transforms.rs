use gents_protocol::output::TerminalOutput;
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::UpgradePlan;
use crate::local::store_migration::{Result, StoreMigrationError};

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

impl From<RequestLifecycleState> for RequestLifecycle {
    fn from(value: RequestLifecycleState) -> Self {
        match value {
            RequestLifecycleState::WorkspaceBindingPending => Self::WorkspaceBindingPending,
            RequestLifecycleState::Pending => Self::Pending,
            RequestLifecycleState::Claimed => Self::Claimed,
            RequestLifecycleState::Processing => Self::Processing,
            RequestLifecycleState::WaitingForBackend => Self::WaitingForBackend,
            RequestLifecycleState::ResumingBackend => Self::ResumingBackend,
            RequestLifecycleState::Completed => Self::Completed,
            RequestLifecycleState::Failed => Self::Failed,
            RequestLifecycleState::Superseded => Self::Superseded,
            RequestLifecycleState::Dead => Self::Dead,
            RequestLifecycleState::Interrupted => Self::Interrupted,
        }
    }
}

impl RequestLifecycle {
    pub fn to_protocol(self) -> RequestLifecycleState {
        match self {
            Self::WorkspaceBindingPending => RequestLifecycleState::WorkspaceBindingPending,
            Self::Pending => RequestLifecycleState::Pending,
            Self::Claimed => RequestLifecycleState::Claimed,
            Self::Processing => RequestLifecycleState::Processing,
            Self::WaitingForBackend => RequestLifecycleState::WaitingForBackend,
            Self::ResumingBackend => RequestLifecycleState::ResumingBackend,
            Self::Completed => RequestLifecycleState::Completed,
            Self::Failed => RequestLifecycleState::Failed,
            Self::Superseded => RequestLifecycleState::Superseded,
            Self::Dead => RequestLifecycleState::Dead,
            Self::Interrupted => RequestLifecycleState::Interrupted,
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

pub fn normalize_request_row(fields: &mut Map<String, Value>) -> Result<bool> {
    if let Some(obj) = fields.get_mut("input").and_then(Value::as_object_mut) {
        let strip_legacy_reply = obj.get("question_reply").is_some_and(|val| {
            !val.is_null()
                && serde_json::from_value::<gents_protocol::question::QuestionReply>(val.clone())
                    .is_err()
        });
        if strip_legacy_reply {
            obj.remove("question_reply");
        }
    }
    let Some(raw) = fields.get("lifecycle_state").and_then(Value::as_str) else {
        return Ok(false);
    };
    let parsed =
        RequestLifecycleState::parse(raw).map_err(|_| StoreMigrationError::UnknownWireToken {
            collection: "AgentRequest".to_owned(),
            field: "lifecycle_state".to_owned(),
            value: raw.to_owned(),
        })?;
    let normalized = normalize_in_flight_request(RequestLifecycle::from(parsed));
    if normalized.cleared_lease {
        fields.insert(
            "lifecycle_state".to_owned(),
            Value::String(normalized.lifecycle.to_protocol().as_str().to_owned()),
        );
        fields.insert("execution_generation".to_owned(), Value::Null);
        fields.insert("execution_lease_expires_at".to_owned(), Value::Null);
        fields.insert("execution_lease_secs".to_owned(), Value::Null);
        fields.insert("workspace_binding_revision".to_owned(), Value::Null);
        if normalized.lifecycle == RequestLifecycle::Interrupted {
            if fields.get("terminal_output").is_none_or(Value::is_null) {
                fields.insert(
                    "terminal_output".to_owned(),
                    serde_json::to_value(TerminalOutput::NoMessage)?,
                );
            }
            if fields
                .get("terminalized_at")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                fields.insert(
                    "terminalized_at".to_owned(),
                    Value::String(chrono::Utc::now().to_rfc3339()),
                );
            }
            if fields
                .get("failure_reason")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                fields.insert(
                    "failure_reason".to_owned(),
                    Value::String("interrupted during store migration".to_owned()),
                );
            }
        }
    }
    Ok(normalized.mutated)
}

pub fn validate_request_input(input: &Value) -> Result<()> {
    if input.is_null() {
        return Ok(());
    }
    let _: RequestInput = serde_json::from_value(input.clone()).map_err(|error| {
        StoreMigrationError::Replay(format!(
            "migrated AgentRequest.input failed RequestInput decode: {error}"
        ))
    })?;
    Ok(())
}
