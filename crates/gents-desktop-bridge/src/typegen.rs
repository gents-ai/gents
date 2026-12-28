use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

mod commands;

use gents_observe::client_runtime::DesktopInitSummary;
use ts_rs::TS;

use crate::accounts::usage::{AccountUsageView, ProviderUsageReadRequest, UsageWindowView};
use crate::inference_setup::InferenceSetupState;
use crate::tauri_commands::inference_setup::{
    ClaudeLoginRequest, ClaudeLoginResult, ClaudeLoginUrl, CodexLoginRequest, CodexLoginResult,
    CodexLoginUrl, GoogleLoginRequest, GoogleLoginResult, GoogleLoginUrl, GrokLoginRequest,
    GrokLoginResult, GrokLoginUrl, InferenceBackendRecommendationRequest,
    InferenceDiscoveryFailure, InferenceDiscoveryRequest, InferenceDiscoveryResult,
    InferenceProbeRequest, InferenceProbeResult, InferenceRecommendationRequest,
    ProviderAccountDisconnectRequest, ProviderAccountRemoveRequest, ProviderAccountRenameRequest,
    ProviderAccountRetrySaveRequest, ProviderAccountView, ProviderAccountsRequest, SignInView,
};
use crate::tauri_commands::lifecycle::DesktopObserverMetrics;
use crate::tauri_commands::workspace::WorkspaceListingView;
use crate::types::*;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

#[cfg(test)]
fn bindings_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/gents-desktop-client/src/generated")
}

fn replace_typescript_identifier(source: &str, from: &str, to: &str) -> String {
    fn is_identifier_char(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
    }

    let bytes = source.as_bytes();
    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    while let Some(offset) = source[cursor..].find(from) {
        let start = cursor + offset;
        let end = start + from.len();
        let left_is_identifier = start > 0 && is_identifier_char(bytes[start - 1]);
        let right_is_identifier = end < bytes.len() && is_identifier_char(bytes[end]);
        output.push_str(&source[cursor..start]);
        if left_is_identifier || right_is_identifier {
            output.push_str(from);
        } else {
            output.push_str(to);
        }
        cursor = end;
    }
    output.push_str(&source[cursor..]);
    output
}

fn normalize_generated_types(dir: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            normalize_generated_types(&path)?;
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("ts") {
            continue;
        }
        let source = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let normalized = replace_typescript_identifier(&source, "bigint", "number")
            .lines()
            .map(|line| {
                let trimmed = line.trim_end();
                if trimmed.starts_with("import type ")
                    && (trimmed.contains(" from \"./") || trimmed.contains(" from \"../"))
                    && trimmed.ends_with("\";")
                    && !trimmed.ends_with(".js\";")
                    && trimmed.rsplit_once(" from \"").is_some_and(|(_, module)| {
                        module.starts_with("./") || module.starts_with("../")
                    })
                {
                    format!("{}.js\";", trimmed.trim_end_matches("\";"))
                } else {
                    trimmed.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(path, normalized).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
fn bridge_visible_derived_types(source: &str, derive_marker: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut derive = String::new();
    let mut collecting_derive = false;
    let mut pending_match = false;

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("#[derive(") || trimmed.starts_with("#[cfg_attr(") {
            derive.clear();
            collecting_derive = true;
        }
        if collecting_derive {
            derive.push_str(trimmed);
            if trimmed.ends_with(")]") {
                collecting_derive = false;
                if derive.contains("derive(") {
                    pending_match |= derive
                        .split(|character: char| {
                            !character.is_ascii_alphanumeric() && character != '_'
                        })
                        .any(|token| token == derive_marker);
                }
            }
            continue;
        }
        if !pending_match {
            continue;
        }
        if trimmed.is_empty()
            || trimmed.starts_with("///")
            || trimmed.starts_with("#[")
            || trimmed.starts_with("//")
        {
            continue;
        }

        let declaration = trimmed
            .strip_prefix("pub struct ")
            .or_else(|| trimmed.strip_prefix("pub enum "))
            .or_else(|| trimmed.strip_prefix("pub(crate) struct "))
            .or_else(|| trimmed.strip_prefix("pub(crate) enum "));
        if let Some(declaration) = declaration {
            let name = declaration
                .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                .next()
                .unwrap_or_default();
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
        pending_match = false;
    }

    names
}

#[cfg(test)]
fn contract_source_paths() -> Vec<PathBuf> {
    fn collect_rust_files(directory: &Path, output: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("read contract source directory") {
            let path = entry.expect("contract source entry").path();
            if path.is_dir() {
                collect_rust_files(&path, output);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
                output.push(path);
            }
        }
    }

    let source_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = vec![
        source_root.join("contract.rs"),
        source_root.join("eval_client.rs"),
        source_root.join("host/protocol.rs"),
        source_root.join("inference_setup.rs"),
        source_root.join("provider_recovery.rs"),
        source_root.join("../../gents-store/src/client_error.rs"),
        source_root.join("../../gents-desktop-core/src/home_reset.rs"),
        source_root.join("tauri_commands/chat.rs"),
        source_root.join("tauri_commands/attachments.rs"),
        source_root.join("tauri_commands/inference_setup.rs"),
        source_root.join("tauri_commands/lifecycle.rs"),
        source_root.join("tauri_commands/workspace.rs"),
        source_root.join("tauri_commands/packs.rs"),
        source_root.join("tauri_commands/allowed_dirs.rs"),
        source_root.join("tauri_commands/eval.rs"),
        source_root.join("tauri_commands/e2e.rs"),
    ];
    collect_rust_files(&source_root.join("types"), &mut paths);
    paths.sort();
    paths
}

fn export_all(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;

    macro_rules! export_types {
        ($($type:ty),+ $(,)?) => {
            $(
                <$type>::export_all_to(dir).map_err(|e| e.to_string())?;
            )+
        };
    }

    export_types!(
        crate::accounts::BackendAuthenticationView,
        ConfiguredActionView,
        crate::host::settings::ConfigEditorEntry,
        gents_observe::client_operations::ConfigEditorDocument,
        crate::accounts::ProviderSignInRequest,
        crate::host::permissions::WorkspacePermissionsRequest,
        crate::host::permissions::WorkspacePermissionsSaveRequest,
        crate::host::permissions::WorkspacePermissionsForgetCommandsRequest,
        crate::host::permissions::WorkspacePermissionScope,
        crate::host::permissions::WorkspacePermissionsState,
        crate::tauri_commands::workspace_permissions::ChatPermissionsScope,
        crate::tauri_commands::workspace_permissions::ChatPermissionsSaveRequest,
        crate::tauri_commands::workspace_permissions::ChatPermissionsForgetCommandsRequest,
        RequestOutputView,
        gents_protocol::file_changes::ToolFileChanges,
        gents_protocol::session_review::SessionReview,
        gents_protocol::session_review::ReviewUndoRequest,
        gents_protocol::session_review::ReviewUndone,
        gents_protocol::file_inventory::FileInventoryObservation,
        gents_protocol::file_inventory::FileInventoryReadAction,
        gents_protocol::file_inventory::FileInventoryImage,
        gents_protocol::file_inventory::FileInventoryImageReference,
        gents_protocol::serve_lifecycle::preparation::RuntimePreparationOutcome,
        gents_protocol::serve_lifecycle::preparation::RuntimePreparationRefusal,
        gents_protocol::serve_lifecycle::preparation::RuntimePreparationReport,
        gents_protocol::serve_lifecycle::preparation::RuntimePreparationResult,
        gents_protocol::client_media::MediaCall,
        gents_protocol::client_media::MediaOperation,
        gents_protocol::client_media::MediaPcmClip,
        gents_protocol::client_media::MediaMessage,
        gents_protocol::client_media::MediaOpened,
        gents_protocol::client_media::MediaHushed,
        crate::host::protocol::ClientMessage,
        crate::host::protocol::ClientCommand,
        crate::host::protocol::HostMessage,
        DesktopInitRequest,
        ManagedServerStartRequest,
        ManagedServerRestartRequest,
        ManagedServerReachRequest,
        ManagedServerResetRequest,
        ManagedServerRootValidationRequest,
        AgentWorkspaceRootSelectRequest,
        gents_protocol::operations::workspace_root::AgentWorkspaceRoot,
        RuntimeAccessConnectRequest,
        RuntimeAccessDecisionRequest,
        HomeRecoveryRequest,
        ChatSendRequest,
        gents_protocol::request_input::AuthoredRequestInput<
            gents_protocol::request_input::RequestAttachment,
        >,
        PendingMessageEditRequest,
        PendingQueueEditRequest,
        PendingMessageSteerRequest,
        PendingQueueEditResult,
        SessionGoalView,
        SessionGoalState,
        SessionGoalNextAction,
        GoalControlView,
        GoalControlAction,
        GoalControlRequest,
        GoalControlResult,
        GoalSubmissionQuery,
        GoalSubmissionReceipt,
        GoalSubmissionOutcome,
        GoalSubmissionRecovery,
        SubmissionWithdrawRequest,
        SubmissionWithdrawal,
        PendingQueueEntryView,
        MailboxItemRequest,
        MailboxItemObservationRequest,
        MailboxItemObservation,
        gents_protocol::mailbox_question::MailboxQuestion,
        SessionForkBeforeRequest,
        SessionForkResult,
        SessionRenameRequest,
        SessionArchiveRequest,
        SessionHistoryRequest,
        SessionHistoryPage,
        gents_protocol::session::SessionArchiveVisibility,
        gents_protocol::session::SessionArchiveReceipt,
        gents_protocol::session::SessionArchiveOutcome,
        NodeConfigSaveRequest,
        DefaultAgentSetRequest,
        ConfigComponentsApplyRequest,
        ConfigComponentsPatchRequest,
        ConfigComponentPatch,
        AgentSaveRequest,
        gents_protocol::agent_identity::AgentIdentityBinding,
        SkillDeleteRequest,
        TaskDeleteRequest,
        ScheduleDeleteRequest,
        TriggerDeleteRequest,
        EventSourceDeleteRequest,
        BackendDeleteRequest,
        InferenceProfileDeleteRequest,
        ToolsDeleteRequest,
        ToolServiceDeleteRequest,
        AgentDeleteRequest,
        ContextDeleteRequest,
        BackendSaveRequest,
        BackendRotationSetRequest,
        InferenceProfileSaveRequest,
        ToolsSaveRequest,
        ToolServiceSaveRequest,
        ToolServiceTestRequest,
        TaskSaveRequest,
        SkillSaveRequest,
        SkillFileReadRequest,
        TaskRunRequest,
        ScheduleSaveRequest,
        ScheduleRunRequest,
        TriggerSaveRequest,
        EventSourceSaveRequest,
        DesktopOperationsSnapshotRequest,
        DesktopSessionProvenanceRequest,
        DesktopInterruptRequest,
        DesktopBackgroundToolRequest,
        DesktopJobControlRequest,
        DesktopProbeMcpServiceRequest,
        InferenceProbeRequest,
        InferenceDiscoveryRequest,
        InferenceSetupState,
        AgentModelSelectionRequest,
        InferenceRecommendationRequest,
        InferenceBackendRecommendationRequest,
        CodexLoginRequest,
        GrokLoginRequest,
        GoogleLoginRequest,
        ClaudeLoginRequest,
        ProviderAccountsRequest,
        ProviderAccountDisconnectRequest,
        ProviderAccountRetrySaveRequest,
        ProviderAccountRenameRequest,
        ProviderAccountRemoveRequest,
        ProviderUsageReadRequest,
    );

    export_types!(
        BridgeErrorCode,
        BridgeError,
        DesktopClientSnapshot,
        DesktopInitSummary,
        ManagedServerState,
        ManagedServerStatus,
        NodeReachView,
        OfferedAddressView,
        ManagedServerRootValidation,
        gents_protocol::operations::skill::SkillFileView,
        ManagedServerResetResult,
        ManagedServerRepairResult,
        ManagedServerRepairOutcome,
        RuntimeRemoveResponse,
        ClientAccessRequestView,
        ToolServiceTestResult,
        TaskRunResult,
        ChatSendResult,
        ClientUpdateEvent,
        SyncHealthView,
        DesktopOperationsSnapshot,
        SessionProvenanceView,
        InterruptRequestResult,
        BackendHealthView,
        MCPServiceHealthView,
        McpServiceProbeResult,
        DerivedCancelCauseView,
        DesktopSessionSnapshot,
        SessionLiveDeltaRequest,
        SessionLiveDeltaView,
        SessionRowsView,
        SessionRowsWindow,
        MessageView,
        QuestionReplyView,
        ToolCallView,
        SessionContextDetailsRequest,
        gents_session::usage::SessionContextDetails,
        WorkspaceListingView,
        DesktopObserverMetrics,
        InferenceProbeResult,
        InferenceDiscoveryFailure,
        InferenceDiscoveryResult,
        gents_inference::backends::setup::InferenceSetupCatalog,
        gents_inference::backends::setup::InferenceProviderOption,
        gents_inference::backends::setup::InferenceAuthOption,
        gents_inference::backends::setup::InferenceProviderId,
        gents_inference::backends::setup::InferenceAuthMethod,
        gents_inference::backends::setup::InferenceModelOption,
        gents_inference::backends::setup::InferenceModelRecommendation,
        gents_inference::backends::setup::RecommendedNumberControl,
        gents_inference::backends::setup::RecommendedIntegerControl,
        gents_inference::backends::setup::RecommendedReasoningControl,
        CodexLoginResult,
        CodexLoginUrl,
        GrokLoginResult,
        GrokLoginUrl,
        GoogleLoginResult,
        GoogleLoginUrl,
        ClaudeLoginResult,
        ClaudeLoginUrl,
        ProviderAccountView,
        crate::tauri_commands::e2e::NativeE2eConfig,
        crate::tauri_commands::e2e::NativeE2eStatus,
        crate::tauri_commands::packs::PackInstallRequest,
        crate::tauri_commands::ux_plugins::UxDataCallRequest,
        crate::tauri_commands::ux_plugins::UxDataCallKind,
        crate::tauri_commands::ux_plugins::UxDataCallResult,
        crate::tauri_commands::ux_plugins::UxDataWatchEvent,
        crate::tauri_commands::ux_plugins::UxDataSurfacesRequest,
        crate::eval_client::EvalRunWatchEvent,
        crate::tauri_commands::eval::EvalPageGateContext,
        crate::tauri_commands::eval::EvalCatalogBridgeRequest,
        crate::tauri_commands::eval::EvalCaseDetailBridgeRequest,
        crate::tauri_commands::eval::EvalLaunchBridgeRequest,
        crate::tauri_commands::eval::EvalBatchLaunchBridgeRequest,
        crate::tauri_commands::eval::EvalCancelBridgeRequest,
        crate::tauri_commands::eval::EvalRunsListBridgeRequest,
        crate::tauri_commands::eval::EvalRunDetailBridgeRequest,
        crate::tauri_commands::eval::EvalTrialDetailBridgeRequest,
        crate::tauri_commands::eval::EvalRunWatchBridgeRequest,
        gents_protocol::operations::eval::EvalSplitParam,
        gents_protocol::operations::eval::EvalLaunchScope,
        gents_protocol::operations::eval::EvalExecutionClass,
        gents_protocol::operations::eval::EvalRunStatus,
        gents_protocol::operations::eval::EvalSplitCount,
        gents_protocol::operations::eval::EvalStagePreview,
        gents_protocol::operations::eval::EvalCatalogCasePreview,
        gents_protocol::operations::eval::EvalCatalogDefinitionSummary,
        gents_protocol::operations::eval::EvalProfileOption,
        gents_protocol::operations::eval::EvalCatalogResponse,
        gents_protocol::operations::eval::EvalCaseSeedDetail,
        gents_protocol::operations::eval::EvalCaseCheckDetail,
        gents_protocol::operations::eval::EvalCaseContinuationDetail,
        gents_protocol::operations::eval::EvalCaseStageDetail,
        gents_protocol::operations::eval::EvalCaseDetailResponse,
        gents_protocol::operations::eval::EvalLaunchCellRequest,
        gents_protocol::operations::eval::EvalLaunchRequest,
        gents_protocol::operations::eval::EvalLaunchReceipt,
        gents_protocol::operations::eval::EvalBatchLaunchRequest,
        gents_protocol::operations::eval::EvalBatchLaunchReceipt,
        gents_protocol::operations::eval::EvalCancelRequest,
        gents_protocol::operations::eval::EvalCancelReceipt,
        gents_protocol::operations::eval::EvalSlotCountsWire,
        gents_protocol::operations::eval::EvalRunCellSummary,
        gents_protocol::operations::eval::EvalDivergenceWire,
        gents_protocol::operations::eval::EvalRunListItem,
        gents_protocol::operations::eval::EvalRunsListResponse,
        gents_protocol::operations::eval::EvalRunDetailResponse,
        gents_protocol::operations::eval::EvalTrialVerdictWire,
        gents_protocol::operations::eval::EvalTrialDetailResponse,
        gents_protocol::operations::eval::EvalErrorBody,
        crate::tauri_commands::packs::PluginBindRequest,
        crate::tauri_commands::packs::PackWireRequest,
        crate::tauri_commands::packs::WorkflowPromoteRequest,
        DynamicWorkflowsView,
        DynamicWorkflowSummary,
        InstalledWorkflowSummary,
        DynamicWorkflowView,
        WorkflowPromoteView,
        gents_protocol::operations::pack::EditedDocuments,
        RequestTimelineView,
        BackendDisplayState,
        InstalledPacksView,
        JoinRequestView,
        JoinRequestDecideRequest,
        JoinRequestDecision,
        JoinRequestDecisionView,
        JoinMemberView,
        JoinHistoryState,
        JoinHistoryEntryView,
        JoinHistoryView,
        PackSearchView,
        PackInfoView,
        PackInstallView,
        PackInstallError,
        PackInstallRefusal,
        PackInstallRefusalClass,
        PackUpdateView,
        PackRemoveView,
        PackLoginView,
        PackLogoutView,
        PackAccountView,
        PackPluginSlotsView,
        PackPluginBindingView,
        DefaultPacksView,
        DefaultPacksApprovalView,
        crate::tauri_commands::packs::DefaultPacksApproveRequest,
        crate::tauri_commands::allowed_dirs::AllowedFoldersView,
        crate::tauri_commands::allowed_dirs::PluginApprovalsView,
        SignInView,
        AccountUsageView,
        crate::provider_recovery::ProviderRecoveryRequest,
        crate::provider_recovery::ProviderRecoveryCandidate,
        crate::provider_recovery::ProviderRecoveryGoal,
        crate::provider_recovery::ProviderRecoveryPlan,
        crate::provider_recovery::ProviderRecoveryAction,
        crate::provider_recovery::ProviderRecoveryApply,
        crate::provider_recovery::ProviderRecoveryResult,
        UsageWindowView,
        gents_protocol::job::JobProgress,
        gents_protocol::job::JobView,
        gents_protocol::job::JobControlKind,
        gents_protocol::job::JobControlOutcome,
        gents_protocol::process_control::OperatorProcessControlRequest,
        gents_protocol::process_control::ProcessControlOutcome,
        gents_protocol::job::JobReadError,
        gents_protocol::job::JobState,
        gents_protocol::job::JobChildState,
        gents_protocol::job::JobPauseReason,
        gents_protocol::job::JobPhaseState,
        gents_protocol::job::JobOrigin,
        gents_protocol::job::JobPhase,
        gents_protocol::job::JobActiveChild,
        gents_protocol::job::JobBudget,
        gents_protocol::job::JobScope,
        gents_protocol::job::JobOutcome,
        gents_protocol::job::JobPinSummary,
        gents_protocol::job::JobChildRow,
        gents_protocol::job::JobUsage,
    );

    commands::export(dir)?;
    let protocol = format!(
        "// Generated from gents-desktop-bridge::host::protocol. Do not edit.\n\nexport const CLIENT_HOST_VERSION = {};\nexport const EDITOR_STORE_BOOTSTRAP_VERSION = {};\nexport const CLIENT_HOST_MAX_FRAME_BYTES = {};\nexport const CLIENT_HOST_MAX_PENDING_CALLS = {};\nexport const CLIENT_HOST_COMMANDS = {} as const;\n",
        crate::host::protocol::PROTOCOL_VERSION,
        crate::host::protocol::EDITOR_STORE_BOOTSTRAP_VERSION,
        crate::host::protocol::MAX_FRAME_BYTES,
        crate::host::protocol::MAX_PENDING_CALLS,
        serde_json::to_string(crate::host::protocol::ClientCommand::NAMES)
            .map_err(|error| error.to_string())?,
    );
    std::fs::write(dir.join("ClientHostProtocol.ts"), protocol)
        .map_err(|error| error.to_string())?;
    let runtime_preparation = format!(
        "// Generated from gents-protocol::serve_lifecycle::preparation. Do not edit.\n\nexport const RUNTIME_PREPARATION_VERSION = {};\n",
        gents_protocol::serve_lifecycle::preparation::RUNTIME_PREPARATION_VERSION,
    );
    std::fs::write(
        dir.join("RuntimePreparationProtocol.ts"),
        runtime_preparation,
    )
    .map_err(|error| error.to_string())?;
    let media = format!(
        "// Generated from gents-protocol::client_media. Do not edit.\n\nexport const MEDIA_HOST_VERSION = {};\nexport const MEDIA_HOST_MAX_FRAME_BYTES = {};\nexport const MEDIA_HOST_MAX_PCM_BYTES = {};\nexport const MEDIA_HOST_MAX_SECONDS = {};\n",
        gents_protocol::client_media::VERSION,
        gents_protocol::client_media::MAX_FRAME_BYTES,
        gents_protocol::client_media::MAX_PCM_BYTES,
        gents_protocol::client_media::MAX_SECONDS,
    );
    std::fs::write(dir.join("MediaHostProtocol.ts"), media).map_err(|error| error.to_string())?;
    normalize_generated_types(dir)?;
    Ok(())
}

fn list_ts_files(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    if !dir.exists() {
        return Ok(names);
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            for nested in list_ts_files(&path)? {
                names.push(format!(
                    "{}/{nested}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        } else if path.extension().and_then(|s| s.to_str()) == Some("ts") {
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

#[test]
fn ts_rs_exports_tagged_enum_and_camel_case_structs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    export_all(tmp.path()).expect("export");
    let commands =
        std::fs::read_to_string(tmp.path().join("DesktopCommands.ts")).expect("DesktopCommands.ts");
    assert!(
        commands.contains("import type { Channel } from \"@tauri-apps/api/core\";")
            && !commands.contains("@tauri-apps/api/core.js")
            && commands.contains("channel: Channel<UxDataWatchEvent>"),
        "the watch command must carry its typed Tauri event channel: {commands}"
    );
    let watch_event = std::fs::read_to_string(tmp.path().join("UxDataWatchEvent.ts"))
        .expect("UxDataWatchEvent.ts");
    assert!(
        watch_event.contains("\"snapshot\"")
            && watch_event.contains("UxDataCallResult")
            && watch_event.contains("\"reconnecting\", delay_ms: number")
            && watch_event.contains("\"error\""),
        "the watch channel must expose its snapshot, reconnecting and error events: {watch_event}"
    );
    let goal = std::fs::read_to_string(tmp.path().join("GoalControlAction.ts"))
        .expect("GoalControlAction.ts");
    assert!(
        goal.contains("\"kind\": \"pause\"") && goal.contains("tokenBudget: string"),
        "goal controls must retain their tagged request shape and exact budget strings: {goal}"
    );

    let timeline = std::fs::read_to_string(tmp.path().join("RenderedTimelineItem.ts"))
        .expect("RenderedTimelineItem.ts");
    assert!(
        timeline.contains("kind") && timeline.contains("userMessage"),
        "tagged enum should surface the serde tag + camelCase variant; got:\n{timeline}"
    );
    assert!(
        timeline.contains("itemKey"),
        "per-variant rename_all should camelCase enum fields; got:\n{timeline}"
    );

    let client_message =
        std::fs::read_to_string(tmp.path().join("ClientMessage.ts")).expect("ClientMessage.ts");
    assert!(
        client_message.contains("\"kind\": \"hello\"")
            && client_message.contains("\"kind\": \"call\""),
        "{client_message}"
    );
    let client_command =
        std::fs::read_to_string(tmp.path().join("ClientCommand.ts")).expect("ClientCommand.ts");
    assert!(
        client_command.contains("\"name\": \"desktop_session_snapshot\"")
            && client_command.contains("\"args\":"),
        "{client_command}"
    );
    let session_args = std::fs::read_to_string(tmp.path().join("SessionSnapshotArgs.ts"))
        .expect("SessionSnapshotArgs.ts");
    assert!(
        session_args.contains("nodeDid:") && session_args.contains("sessionId:"),
        "{session_args}"
    );

    let bootstrap = std::fs::read_to_string(tmp.path().join("DesktopBootstrapSummary.ts"))
        .expect("DesktopBootstrapSummary.ts");
    assert!(
        bootstrap.contains("defaultNodeHome") && bootstrap.contains("clientStateExists"),
        "serde rename_all camelCase should be reflected; got:\n{bootstrap}"
    );
    assert!(
        bootstrap.contains("initConfigStatus?: InitConfigStatus | null"),
        "optional nullable bootstrap status should match the wire shape; got:\n{bootstrap}"
    );
    let runtime = std::fs::read_to_string(tmp.path().join("DesktopRuntimeSnapshot.ts"))
        .expect("DesktopRuntimeSnapshot.ts");
    assert!(
        runtime.contains("operatorConfigAuthoritativeNodeDids?: Array<string>"),
        "operator-config authority is optional and absent when unavailable; got:\n{runtime}"
    );
    let error = std::fs::read_to_string(tmp.path().join("BridgeError.ts")).expect("BridgeError.ts");
    assert!(
        error.contains("retryable"),
        "BridgeError fields; got:\n{error}"
    );

    let recovery = std::fs::read_to_string(tmp.path().join("ProviderRecoveryAction.ts"))
        .expect("ProviderRecoveryAction.ts");
    assert!(
        recovery.contains("\"kind\": \"move_profile\""),
        "recovery commands must preserve the serde tag: {recovery}"
    );

    assert!(
        !timeline.contains("bigint"),
        "serde IPC integers must be emitted as JavaScript numbers; got:\n{timeline}"
    );
}

#[test]
fn all_bridge_visible_contract_roots_are_generated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    export_all(tmp.path()).expect("export");

    let files = list_ts_files(tmp.path())
        .expect("list generated")
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    let mut wire_types = std::collections::BTreeSet::new();
    let mut typescript_types = std::collections::BTreeSet::new();
    for path in contract_source_paths() {
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        wire_types.extend(bridge_visible_derived_types(&source, "Serialize"));
        wire_types.extend(bridge_visible_derived_types(&source, "Deserialize"));
        typescript_types.extend(bridge_visible_derived_types(&source, "TS"));
    }
    assert!(
        wire_types.is_subset(&typescript_types),
        "bridge-visible serialized/deserialized types without TS derive: {:?}",
        wire_types.difference(&typescript_types).collect::<Vec<_>>()
    );
    for expected in typescript_types.iter().map(|name| format!("{name}.ts")) {
        assert!(
            files.contains(&expected),
            "missing generated bridge contract {expected}"
        );
    }

    for inference_wire_type in [
        "InferenceProbeRequest.ts",
        "InferenceProbeResult.ts",
        "CodexLoginRequest.ts",
        "CodexLoginResult.ts",
        "CodexLoginUrl.ts",
        "GrokLoginRequest.ts",
        "GrokLoginResult.ts",
        "GrokLoginUrl.ts",
        "GoogleLoginRequest.ts",
        "GoogleLoginResult.ts",
        "GoogleLoginUrl.ts",
        "ClaudeLoginRequest.ts",
        "ClaudeLoginResult.ts",
        "ClaudeLoginUrl.ts",
        "ProviderAccountRetrySaveRequest.ts",
    ] {
        assert!(
            files.contains(inference_wire_type),
            "inference onboarding wire type {inference_wire_type} is not generated"
        );
    }
}

#[test]
fn bigint_normalization_only_rewrites_typescript_identifier_tokens() {
    let source = "type Wire = bigint | Array<bigint>; type bigintCounter = string;\n";
    assert_eq!(
        replace_typescript_identifier(source, "bigint", "number"),
        "type Wire = number | Array<number>; type bigintCounter = string;\n"
    );
}

#[test]
fn generated_imports_keep_package_specifiers_and_suffix_relative_modules() {
    let dir = tempfile::tempdir().expect("generated directory");
    let path = dir.path().join("Example.ts");
    std::fs::write(
        &path,
        "import type { Channel } from \"@tauri-apps/api/core\";\nimport type { A } from \"./A\";\nimport type { B } from \"../B\";\nimport type { C } from \"./C.js\";\n",
    )
    .unwrap();
    normalize_generated_types(dir.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "import type { Channel } from \"@tauri-apps/api/core\";\nimport type { A } from \"./A.js\";\nimport type { B } from \"../B.js\";\nimport type { C } from \"./C.js\";\n"
    );
}

#[test]
fn inventory_wire_tags_survive_type_generation() {
    use gents_protocol::file_inventory::{FileImageMetadata, FileInventoryReadAction};
    use ts_rs::TS;
    let declarations = [
        (
            FileInventoryReadAction::decl(),
            vec![
                serde_json::to_value(FileInventoryReadAction::default()).unwrap(),
                serde_json::to_value(FileInventoryReadAction::Advance {}).unwrap(),
                serde_json::to_value(FileInventoryReadAction::Refresh {
                    attempt_id: "attempt".into(),
                })
                .unwrap(),
            ],
        ),
        (
            FileImageMetadata::decl(),
            vec![
                serde_json::to_value(FileImageMetadata::Missing {}).unwrap(),
                serde_json::to_value(FileImageMetadata::File {
                    content_hash: "hash".into(),
                })
                .unwrap(),
                serde_json::to_value(FileImageMetadata::Unavailable {
                    reason: gents_protocol::file_changes::ImageFailure::TooLarge,
                })
                .unwrap(),
            ],
        ),
    ];
    for metadata in [
        serde_json::json!({"kind":"missing", "data":"unexpected image bytes"}),
        serde_json::json!({"kind":"file", "content_hash":"hash", "data":"unexpected image bytes"}),
    ] {
        assert!(serde_json::from_value::<FileImageMetadata>(metadata).is_err());
    }
    for (declaration, variants) in declarations {
        for variant in variants {
            let kind = variant["kind"]
                .as_str()
                .expect("native internally tagged wire value");
            assert!(
                declaration.contains(&format!("\"kind\": \"{kind}\"")),
                "generated declaration lost native tag {kind}: {declaration}"
            );
        }
    }
}

#[test]
fn committed_bindings_match_regeneration() {
    let tmp = tempfile::tempdir().expect("tempdir");
    export_all(tmp.path()).expect("export");

    let expected_files = list_ts_files(tmp.path()).expect("list generated");
    let committed = bindings_dir();
    let actual_files = list_ts_files(&committed).unwrap_or_default();
    assert_eq!(
        actual_files,
        expected_files,
        "bindings file set drifted under {}. Regenerate with:\n  cargo run -p gents-desktop-bridge --features typegen --bin gents-desktop-typegen",
        committed.display()
    );

    for name in &expected_files {
        let expected = std::fs::read_to_string(tmp.path().join(name)).expect("read generated");
        let actual = std::fs::read_to_string(committed.join(name)).unwrap_or_else(|_| {
            panic!(
                "missing committed binding {name} under {}. Regenerate with:\n  cargo run -p gents-desktop-bridge --features typegen --bin gents-desktop-typegen",
                committed.display()
            )
        });
        assert_eq!(
            actual,
            expected,
            "binding {name} drifted under {}. Regenerate with:\n  cargo run -p gents-desktop-bridge --features typegen --bin gents-desktop-typegen",
            committed.display()
        );
    }
}

pub fn write_bindings(dir: &Path) -> Result<(), String> {
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    export_all(temporary.path())?;
    let expected = list_ts_files(temporary.path())?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    for obsolete in list_ts_files(dir)? {
        if !expected.contains(&obsolete) {
            std::fs::remove_file(dir.join(obsolete)).map_err(|error| error.to_string())?;
        }
    }
    for name in expected {
        let path = dir.join(&name);
        std::fs::create_dir_all(path.parent().ok_or("binding has no directory")?)
            .map_err(|error| error.to_string())?;
        let source =
            std::fs::read(temporary.path().join(name)).map_err(|error| error.to_string())?;
        if std::fs::read(&path).ok().as_deref() != Some(source.as_slice()) {
            std::fs::write(path, source).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[test]
fn media_commands_preserve_the_native_tag_in_generated_types() {
    use gents_protocol::client_media::{MediaCall, MediaOperation};
    let call: MediaCall = serde_json::from_value(serde_json::json!({
        "id":1,"operation":{"command":"hello","version":2},
    }))
    .unwrap();
    assert!(matches!(
        call.operation,
        MediaOperation::Hello { version: 2 }
    ));
    assert!(MediaOperation::decl().contains("\"command\": \"hello\""));
    assert!(MediaOperation::decl().contains("\"command\": \"speak\""));
}

#[test]
fn eval_capture_types_preserve_native_wire_tags() {
    use gents_documents::EvalCapture;
    let declaration = EvalCapture::decl();
    for capture in [
        EvalCapture::Schema {
            name: "schema".into(),
            collections: vec!["Part".into()],
        },
        EvalCapture::Documents {
            name: "rows".into(),
            collection: "Part".into(),
            filter: serde_json::json!({}),
            fields: vec![],
            signer: false,
            signed_by: None,
        },
        EvalCapture::File {
            name: "files".into(),
            glob: "*.json".into(),
        },
        EvalCapture::Runs {
            name: "runs".into(),
            trigger_id: None,
            source_collection: None,
            of_seed: false,
        },
    ] {
        let wire = serde_json::to_value(capture).unwrap();
        let tag = format!("\"kind\": \"{}\"", wire["kind"].as_str().unwrap());
        assert!(declaration.contains(&tag), "{declaration}");
    }
}

#[test]
fn canonical_config_requests_preserve_compact_authoring_and_auth_wire_tags() {
    let dir = tempfile::tempdir().expect("generated directory");
    gents_documents::mailbox_write_decl::MailboxNotificationPolicy::export_all_to(dir.path())
        .expect("notification export");
    let notification = std::fs::read_to_string(dir.path().join("NotificationIdentity.ts")).unwrap();
    assert!(
        notification.contains("\"mode\": \"event\""),
        "{notification}"
    );
    assert!(
        notification.contains("\"mode\": \"condition\""),
        "{notification}"
    );
    BackendSaveRequest::export_all_to(dir.path()).expect("backend export");
    ToolsSaveRequest::export_all_to(dir.path()).expect("tools export");
    ToolServiceSaveRequest::export_all_to(dir.path()).expect("service export");
    AgentSaveRequest::export_all_to(dir.path()).expect("agent export");
    InferenceProfileSaveRequest::export_all_to(dir.path()).expect("profile export");
    normalize_generated_types(dir.path()).expect("wire number normalization");
    let agent = std::fs::read_to_string(dir.path().join("Agent.ts")).unwrap();
    assert!(agent.contains("inference_profile_id: string"));
    assert!(!agent.contains("inference_profile_id?:"));
    let effort = std::fs::read_to_string(dir.path().join("ReasoningEffort.ts")).unwrap();
    assert!(effort.contains("high") && effort.contains("none"));
    let auth = std::fs::read_to_string(dir.path().join("BackendAuth.ts")).unwrap();
    for configured in [
        gents_documents::BackendAuth::Unauthenticated,
        gents_documents::BackendAuth::ApiKey {
            key: "secret".into(),
        },
        gents_documents::BackendAuth::Environment {
            variable: "API_KEY".into(),
        },
        gents_documents::BackendAuth::NodeOAuth { account_ref: None },
    ] {
        let wire = serde_json::to_value(configured).unwrap();
        assert!(auth.contains(wire["kind"].as_str().unwrap()));
    }
    assert!(auth.contains("kind"));
    let tools = std::fs::read_to_string(dir.path().join("Tools.ts")).unwrap();
    assert!(tools.contains("host?: HostTools | null"));
    assert!(tools.contains("tags?: Array<string> | null"));
    for compact in [
        serde_json::json!({"document":{"tools_id":"tools","node_did":"did:test:owner"}}),
        serde_json::json!({"document":{"tools_id":"tools","node_did":"did:test:owner","tags":null,"host":{"files":{"mode":null}}}}),
    ] {
        serde_json::from_value::<ToolsSaveRequest>(compact).unwrap();
    }
    assert!(
        serde_json::from_value::<ToolsSaveRequest>(serde_json::json!({
            "document":{"tools_id":"tools","node_did":"did:test:owner","enable_file_tools":true}
        }))
        .is_err()
    );
}

#[test]
fn retained_file_image_discriminants_match_native_serialization() {
    use gents_protocol::file_changes::{FileImage, FilePermissions, ImageFailure};
    let declaration = FileImage::decl();
    for image in [
        FileImage::Missing,
        FileImage::File {
            content_hash: String::new(),
            data: String::new(),
            permissions: FilePermissions {
                readonly: false,
                unix_mode: None,
            },
            links: None,
        },
        FileImage::Unavailable {
            reason: ImageFailure::MutationIncomplete,
        },
    ] {
        let value = serde_json::to_value(image).unwrap();
        let discriminator = format!(r#""kind": "{}""#, value["kind"].as_str().unwrap());
        assert!(declaration.contains(&discriminator), "{declaration}");
    }
}
