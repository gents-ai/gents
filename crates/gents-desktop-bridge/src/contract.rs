#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandContract {
    pub name: String,
    pub permission_set: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionSetContract {
    pub name: String,
    pub kind: String,
}

pub const CLIENT_UPDATED_EVENT: &str = "desktop://client-updated";
pub const CODEX_LOGIN_URL_EVENT: &str = "desktop://codex-login-url";
pub const MANAGED_SERVER_UPDATED_EVENT: &str = "desktop://managed-server-updated";
pub const APP_QUIT_FAILED_EVENT: &str = "desktop://app-quit-failed";
pub const MANAGED_SERVER_TRAY_START_EVENT: &str = "desktop://managed-server-tray-start";
pub const MANAGED_SERVER_TRAY_STOP_EVENT: &str = "desktop://managed-server-tray-stop";
pub const GROK_LOGIN_URL_EVENT: &str = "desktop://grok-login-url";
pub const GOOGLE_LOGIN_URL_EVENT: &str = "desktop://google-login-url";
pub const CLAUDE_LOGIN_URL_EVENT: &str = "desktop://claude-login-url";
pub const PLUGIN_APPROVALS_CHANGED_EVENT: &str = "desktop://plugin-approvals-changed";

pub fn command_inventory() -> Vec<CommandContract> {
    let entries: &[(&str, &str)] = &[
        ("desktop_client_snapshot", "core"),
        ("desktop_observer_metrics", "core"),
        ("desktop_client_start", "client-lifecycle"),
        ("desktop_client_shutdown", "client-lifecycle"),
        ("desktop_set_selected_node", "client-lifecycle"),
        ("desktop_node_reconnect", "client-lifecycle"),
        ("desktop_app_quit", "client-lifecycle"),
        ("desktop_client_reset", "client-lifecycle"),
        ("desktop_init_local_standard", "runtime-admin"),
        ("desktop_managed_server_status", "runtime-admin"),
        ("desktop_managed_server_start", "runtime-admin"),
        ("desktop_managed_server_enroll", "runtime-admin"),
        ("desktop_managed_server_stop", "runtime-admin"),
        ("desktop_managed_server_set_auto_start", "runtime-admin"),
        ("desktop_managed_server_reach", "runtime-admin"),
        ("desktop_managed_server_set_reach", "runtime-admin"),
        ("desktop_managed_server_restart", "runtime-admin"),
        ("desktop_managed_server_reset", "runtime-admin"),
        ("desktop_managed_server_repair", "runtime-admin"),
        ("desktop_managed_server_validate_root", "runtime-admin"),
        ("desktop_agent_workspace_root_select", "runtime-admin"),
        ("desktop_managed_server_open_login_items", "runtime-admin"),
        ("desktop_join_requests_list", "runtime-admin"),
        ("desktop_join_request_decide", "runtime-admin"),
        ("desktop_join_members_list", "runtime-admin"),
        ("desktop_join_history_read", "runtime-admin"),
        ("desktop_open_db_explorer", "runtime-admin"),
        ("desktop_open_external_url", "external-links"),
        ("desktop_pack_installed", "packs-read"),
        ("desktop_pack_search", "packs-read"),
        ("desktop_pack_info", "packs-read"),
        ("desktop_pack_whoami", "packs-read"),
        ("desktop_pack_plugin_slots", "packs-read"),
        ("desktop_pack_wire_sources", "packs-read"),
        ("desktop_default_packs", "packs-read"),
        ("desktop_workflows_dynamic", "packs-read"),
        ("desktop_workflow_dynamic", "packs-read"),
        ("desktop_pack_install", "packs-admin"),
        ("desktop_pack_update", "packs-admin"),
        ("desktop_pack_remove", "packs-admin"),
        ("desktop_pack_login", "packs-admin"),
        ("desktop_pack_logout", "packs-admin"),
        ("desktop_pack_plugin_bind", "packs-admin"),
        ("desktop_pack_wire", "packs-admin"),
        ("desktop_default_packs_approve", "packs-admin"),
        ("desktop_workflow_promote", "packs-admin"),
        ("desktop_allowed_dirs_list", "allowed-dirs-read"),
        ("desktop_plugin_approvals_pending", "allowed-dirs-read"),
        ("desktop_allowed_dirs_add", "allowed-dirs-admin"),
        ("desktop_allowed_dirs_remove", "allowed-dirs-admin"),
        ("desktop_plugin_approval_decide", "allowed-dirs-admin"),
        ("desktop_ux_plugins_list", "ux-plugins-read"),
        ("desktop_ux_plugin_source", "ux-plugins-read"),
        ("desktop_ux_data_surfaces", "ux-plugins-read"),
        ("desktop_ux_data_watch", "ux-plugins-read"),
        ("desktop_ux_data_unwatch", "ux-plugins-read"),
        ("desktop_ux_data_call", "ux-plugins-call"),
        ("desktop_eval_catalog", "eval-read"),
        ("desktop_eval_case_detail", "eval-read"),
        ("desktop_eval_runs_list", "eval-read"),
        ("desktop_eval_run_detail", "eval-read"),
        ("desktop_eval_trial_detail", "eval-read"),
        ("desktop_eval_run_watch", "eval-read"),
        ("desktop_eval_run_unwatch", "eval-read"),
        ("desktop_eval_launch", "eval-control"),
        ("desktop_eval_launch_batch", "eval-control"),
        ("desktop_eval_cancel", "eval-control"),
        ("desktop_plugin_approval_subscribe", "allowed-dirs-admin"),
        ("desktop_plugin_approval_unsubscribe", "allowed-dirs-admin"),
        (
            "desktop_workspace_permissions",
            "workspace-permissions-read",
        ),
        (
            "desktop_workspace_permissions_save",
            "workspace-permissions-admin",
        ),
        (
            "desktop_workspace_permissions_forget_commands",
            "workspace-permissions-admin",
        ),
        ("desktop_session_snapshot", "session-read"),
        ("desktop_session_context_details", "session-read"),
        ("desktop_session_live_delta", "session-read"),
        ("desktop_session_rows", "session-read"),
        ("desktop_tool_file_changes", "session-read"),
        ("desktop_session_review", "session-read"),
        ("desktop_review_undo", "review-control"),
        ("desktop_session_goal", "session-read"),
        ("desktop_session_reload", "session-control"),
        ("desktop_request_timeline", "trace-read"),
        ("desktop_chat_send", "chat-write"),
        ("desktop_attachment_read", "session-read"),
        ("desktop_request_attachments", "session-read"),
        ("desktop_pending_queue_edit", "chat-write"),
        ("desktop_pending_message_steer", "chat-write"),
        ("desktop_goal_control", "chat-write"),
        ("desktop_goal_submission_recover", "chat-write"),
        ("desktop_goal_submission_resume", "chat-write"),
        ("desktop_goal_submission_acknowledge", "chat-write"),
        ("desktop_submission_withdraw", "chat-write"),
        ("desktop_session_fork_before_message", "chat-write"),
        ("desktop_session_rename", "chat-write"),
        ("desktop_session_archive", "chat-write"),
        ("desktop_mailbox_observe", "mailbox-read"),
        ("desktop_mailbox_start_request", "mailbox-control"),
        ("desktop_mailbox_dismiss", "mailbox-control"),
        ("desktop_request_retry", "resend-control"),
        ("desktop_workspace_list", "workspace-read"),
        ("desktop_runtime_remove", "fleet-admin"),
        ("desktop_runtime_rename", "fleet-admin"),
        ("desktop_runtime_invite_create", "fleet-admin"),
        ("desktop_runtime_access_request", "fleet-admin"),
        ("desktop_runtime_access_list", "fleet-read"),
        ("desktop_runtime_access_decide", "fleet-admin"),
        ("desktop_home_recover", "fleet-admin"),
        ("desktop_home_recovery_available", "fleet-read"),
        ("desktop_operations_snapshot", "operations-read"),
        ("desktop_session_provenance", "operations-read"),
        ("desktop_list_backends_with_health", "operations-read"),
        ("desktop_list_mcp_services_with_health", "operations-read"),
        ("desktop_probe_mcp_service", "operations-read"),
        ("desktop_jobs_list", "operations-read"),
        ("desktop_job_view", "operations-read"),
        ("desktop_interrupt_request", "interrupt-control"),
        ("desktop_job_control", "interrupt-control"),
        ("desktop_process_control", "interrupt-control"),
        ("desktop_background_tool", "interrupt-control"),
        ("desktop_node_config_save", "config-write"),
        ("desktop_default_agent_set", "config-write"),
        ("desktop_config_components_apply", "config-write"),
        ("desktop_config_components_patch", "config-write"),
        ("desktop_agent_save", "config-write"),
        ("desktop_agent_identity_provision", "config-write"),
        ("desktop_skill_save", "config-write"),
        ("desktop_skill_delete", "config-write"),
        ("desktop_skill_file_read", "config-write"),
        ("desktop_task_delete", "config-write"),
        ("desktop_schedule_delete", "config-write"),
        ("desktop_trigger_delete", "config-write"),
        ("desktop_backend_delete", "config-write"),
        ("desktop_inference_profile_delete", "config-write"),
        ("desktop_tools_delete", "config-write"),
        ("desktop_tool_service_delete", "config-write"),
        ("desktop_agent_delete", "config-write"),
        ("desktop_context_delete", "config-write"),
        ("desktop_backend_save", "config-write"),
        ("desktop_backend_rotation_set", "config-write"),
        ("desktop_inference_profile_save", "config-write"),
        ("desktop_tools_save", "config-write"),
        ("desktop_tool_service_save", "config-write"),
        ("desktop_tool_service_test", "config-write"),
        ("desktop_probe_inference_endpoint", "config-write"),
        ("desktop_inference_setup_catalog", "config-write"),
        ("desktop_inference_models_discover", "config-write"),
        ("desktop_inference_model_recommendation", "config-write"),
        ("desktop_inference_backend_recommendation", "config-write"),
        ("desktop_codex_login", "config-write"),
        ("desktop_codex_login_cancel", "config-write"),
        ("desktop_grok_login", "config-write"),
        ("desktop_grok_login_cancel", "config-write"),
        ("desktop_google_login", "config-write"),
        ("desktop_google_login_cancel", "config-write"),
        ("desktop_claude_login", "config-write"),
        ("desktop_claude_login_cancel", "config-write"),
        ("desktop_provider_accounts_list", "provider-accounts-read"),
        ("desktop_provider_account_disconnect", "config-write"),
        ("desktop_provider_account_retry_save", "config-write"),
        ("desktop_provider_account_rename", "config-write"),
        ("desktop_provider_account_remove", "config-write"),
        ("desktop_provider_usage_read", "config-write"),
        ("desktop_provider_recovery_plan", "config-write"),
        ("desktop_provider_recovery_apply", "config-write"),
        ("desktop_task_save", "tasks"),
        ("desktop_schedule_save", "tasks"),
        ("desktop_schedule_run", "tasks"),
        ("desktop_trigger_save", "tasks"),
        ("desktop_event_source_save", "tasks"),
        ("desktop_event_source_delete", "config-write"),
        ("desktop_task_run", "tasks"),
        ("desktop_native_e2e_config", "native-e2e"),
        ("desktop_native_e2e_status", "native-e2e"),
    ];
    entries
        .iter()
        .map(|(name, set)| CommandContract {
            name: (*name).to_string(),
            permission_set: (*set).to_string(),
        })
        .collect()
}

pub fn permission_set_inventory() -> Vec<PermissionSetContract> {
    [
        ("default", "bundle"),
        ("core", "read"),
        ("client-lifecycle", "mutate"),
        ("runtime-admin", "mutate"),
        ("session-read", "read"),
        ("session-control", "mutate"),
        ("trace-read", "read"),
        ("chat-write", "mutate"),
        ("mailbox-read", "read"),
        ("mailbox-control", "mutate"),
        ("review-control", "mutate"),
        ("resend-control", "mutate"),
        ("fleet-read", "read"),
        ("workspace-read", "read"),
        ("external-links", "mutate"),
        ("packs-read", "read"),
        ("packs-admin", "mutate"),
        ("allowed-dirs-read", "read"),
        ("allowed-dirs-admin", "mutate"),
        ("workspace-permissions-read", "read"),
        ("workspace-permissions-admin", "mutate"),
        ("ux-plugins-read", "read"),
        ("ux-plugins-call", "mutate"),
        ("eval-read", "read"),
        ("eval-control", "mutate"),
        ("fleet-admin", "mutate"),
        ("operations-read", "read"),
        ("interrupt-control", "mutate"),
        ("config-read", "read"),
        ("config-write", "mutate"),
        ("provider-accounts-read", "read"),
        ("tasks", "mutate"),
        ("native-e2e", "bundle"),
        ("full", "bundle"),
    ]
    .into_iter()
    .map(|(name, kind)| PermissionSetContract {
        name: name.to_string(),
        kind: kind.to_string(),
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::{BTreeMap, BTreeSet};
    #[derive(Debug, Deserialize)]
    struct PermissionSetFile {
        set: Vec<PermissionSetDefinition>,
    }

    #[derive(Debug, Deserialize)]
    struct DefaultPermissionFile {
        default: PermissionSetDefinition,
    }

    #[derive(Debug, Deserialize)]
    struct PermissionSetDefinition {
        identifier: Option<String>,
        permissions: Vec<String>,
    }

    fn inventory_by_name() -> BTreeMap<String, String> {
        command_inventory()
            .into_iter()
            .map(|command| (command.name, command.permission_set))
            .collect()
    }

    fn build_script_commands() -> BTreeSet<String> {
        let source = include_str!("../build.rs");
        let block = source
            .split_once("const COMMANDS: &[&str] = &[")
            .expect("build.rs COMMANDS declaration")
            .1
            .split_once("];")
            .expect("build.rs COMMANDS terminator")
            .0;
        block
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix('"')
                    .and_then(|line| line.strip_suffix("\","))
                    .map(str::to_string)
            })
            .collect()
    }

    fn plugin_handler_commands() -> BTreeSet<String> {
        let source = include_str!("plugin.rs");
        let block = source
            .split_once("tauri::generate_handler![")
            .expect("plugin generate_handler declaration")
            .1
            .split_once("])")
            .expect("plugin generate_handler terminator")
            .0;
        block
            .lines()
            .filter_map(|line| {
                let path = line.trim().trim_end_matches(',');
                path.contains("::")
                    .then(|| path.rsplit("::").next().expect("command path").to_string())
            })
            .collect()
    }

    fn permission_to_command(permission: &str) -> Option<String> {
        permission
            .strip_prefix("allow-")
            .map(|name| name.replace('-', "_"))
    }

    #[test]
    fn command_contract_matches_plugin_build_and_permission_sets() {
        let inventory = inventory_by_name();
        let inventory_names = inventory.keys().cloned().collect::<BTreeSet<_>>();
        assert_eq!(
            plugin_handler_commands(),
            inventory_names,
            "plugin generate_handler! and contract command inventory drifted"
        );
        assert_eq!(
            build_script_commands(),
            inventory_names,
            "build.rs COMMANDS and contract command inventory drifted"
        );

        let permission_file: PermissionSetFile =
            toml::from_str(include_str!("../permissions/sets.toml"))
                .expect("permissions/sets.toml parses");
        let actual_set_ids = permission_file
            .set
            .iter()
            .filter_map(|set| set.identifier.clone())
            .collect::<BTreeSet<_>>();
        let advertised_set_ids = permission_set_inventory()
            .into_iter()
            .map(|set| set.name)
            .filter(|name| name != "default" && name != "config-read")
            .collect::<BTreeSet<_>>();
        assert_eq!(
            actual_set_ids, advertised_set_ids,
            "permissions/sets.toml and advertised permission-set inventory drifted"
        );

        for set in permission_file
            .set
            .iter()
            .filter(|set| set.identifier.as_deref() != Some("full"))
        {
            let set_id = set.identifier.as_deref().expect("set identifier");
            let actual_commands = set
                .permissions
                .iter()
                .map(|permission| {
                    permission_to_command(permission).unwrap_or_else(|| {
                        panic!("{set_id} contains non-command permission {permission}")
                    })
                })
                .collect::<BTreeSet<_>>();
            let expected_commands = inventory
                .iter()
                .filter(|(_, permission_set)| permission_set.as_str() == set_id)
                .map(|(command, _)| command.clone())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                actual_commands, expected_commands,
                "permission set {set_id} and contract command assignments drifted"
            );
        }

        let default_file: DefaultPermissionFile =
            toml::from_str(include_str!("../permissions/default.toml"))
                .expect("permissions/default.toml parses");
        let default_commands = default_file
            .default
            .permissions
            .iter()
            .map(|permission| {
                permission_to_command(permission)
                    .unwrap_or_else(|| panic!("default contains non-command {permission}"))
            })
            .collect::<BTreeSet<_>>();
        let expected_default_commands = inventory
            .iter()
            .filter(|(_, set)| set.as_str() == "core" || set.as_str() == "client-lifecycle")
            .map(|(command, _)| command.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            default_commands, expected_default_commands,
            "permissions/default.toml must compose exactly core + client-lifecycle"
        );

        let full = permission_file
            .set
            .iter()
            .find(|set| set.identifier.as_deref() == Some("full"))
            .expect("permissions/sets.toml full bundle");
        let full_references = full.permissions.iter().cloned().collect::<BTreeSet<_>>();
        let mut expected_full_references = actual_set_ids
            .iter()
            .filter(|set_id| {
                !matches!(
                    set_id.as_str(),
                    "full" | "native-e2e" | "core" | "client-lifecycle" | "runtime-admin"
                )
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        expected_full_references.insert("default".to_string());
        assert_eq!(
            full_references, expected_full_references,
            "cross-platform full bundle must exclude desktop-only runtime administration"
        );

        let sets_by_id = permission_file
            .set
            .iter()
            .filter_map(|set| {
                set.identifier
                    .as_ref()
                    .map(|identifier| (identifier.as_str(), set))
            })
            .collect::<BTreeMap<_, _>>();
        let mut expanded_full_commands = BTreeSet::new();
        for reference in &full.permissions {
            let permissions = if reference == "default" {
                &default_file.default.permissions
            } else {
                &sets_by_id
                    .get(reference.as_str())
                    .unwrap_or_else(|| panic!("full references unknown set {reference}"))
                    .permissions
            };
            for permission in permissions {
                expanded_full_commands.insert(permission_to_command(permission).unwrap_or_else(
                    || panic!("full member {reference} contains non-command {permission}"),
                ));
            }
        }
        let expected_production_commands = inventory
            .iter()
            .filter(|(_, set)| !matches!(set.as_str(), "native-e2e" | "runtime-admin"))
            .map(|(command, _)| command.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            expanded_full_commands, expected_production_commands,
            "cross-platform full bundle must exclude native-e2e and desktop-only runtime commands"
        );
    }

    #[test]
    fn no_fine_grained_permission_set_mixes_read_and_mutate() {
        let mut kinds = std::collections::BTreeMap::<String, String>::new();
        for set in permission_set_inventory() {
            if let Some(existing) = kinds.insert(set.name.clone(), set.kind.clone()) {
                assert_eq!(existing, set.kind, "set {} has mixed kinds", set.name);
            }
        }
        const COMMAND_KINDS: &[(&str, &str)] = &[
            ("desktop_client_snapshot", "read"),
            ("desktop_observer_metrics", "read"),
            ("desktop_client_start", "mutate"),
            ("desktop_client_shutdown", "mutate"),
            ("desktop_set_selected_node", "mutate"),
            ("desktop_node_reconnect", "mutate"),
            ("desktop_app_quit", "mutate"),
            ("desktop_client_reset", "mutate"),
            ("desktop_init_local_standard", "mutate"),
            ("desktop_managed_server_status", "mutate"),
            ("desktop_managed_server_start", "mutate"),
            ("desktop_managed_server_enroll", "mutate"),
            ("desktop_managed_server_stop", "mutate"),
            ("desktop_managed_server_set_auto_start", "mutate"),
            ("desktop_managed_server_reach", "mutate"),
            ("desktop_managed_server_set_reach", "mutate"),
            ("desktop_managed_server_restart", "mutate"),
            ("desktop_managed_server_reset", "mutate"),
            ("desktop_managed_server_repair", "mutate"),
            ("desktop_managed_server_validate_root", "mutate"),
            ("desktop_agent_workspace_root_select", "mutate"),
            ("desktop_managed_server_open_login_items", "mutate"),
            // signs an operator query with the co-hosted node's own key, so it
            // sits with that node's administration
            ("desktop_join_requests_list", "mutate"),
            ("desktop_join_request_decide", "mutate"),
            ("desktop_join_members_list", "mutate"),
            ("desktop_join_history_read", "mutate"),
            ("desktop_open_db_explorer", "mutate"),
            ("desktop_open_external_url", "mutate"),
            ("desktop_pack_installed", "read"),
            ("desktop_pack_search", "read"),
            ("desktop_pack_info", "read"),
            ("desktop_pack_whoami", "read"),
            ("desktop_pack_plugin_slots", "read"),
            ("desktop_pack_wire_sources", "read"),
            ("desktop_default_packs", "read"),
            ("desktop_workflows_dynamic", "read"),
            ("desktop_workflow_dynamic", "read"),
            ("desktop_pack_install", "mutate"),
            ("desktop_pack_update", "mutate"),
            ("desktop_pack_remove", "mutate"),
            ("desktop_pack_login", "mutate"),
            ("desktop_pack_logout", "mutate"),
            ("desktop_pack_plugin_bind", "mutate"),
            ("desktop_pack_wire", "mutate"),
            ("desktop_default_packs_approve", "mutate"),
            ("desktop_workflow_promote", "mutate"),
            ("desktop_allowed_dirs_list", "read"),
            ("desktop_plugin_approvals_pending", "read"),
            ("desktop_allowed_dirs_add", "mutate"),
            ("desktop_allowed_dirs_remove", "mutate"),
            ("desktop_plugin_approval_decide", "mutate"),
            // the source read may run a sealed, budgeted producer; it changes
            // nothing of the operator's, so it reads
            ("desktop_ux_plugins_list", "read"),
            ("desktop_ux_plugin_source", "read"),
            ("desktop_ux_data_surfaces", "read"),
            ("desktop_ux_data_watch", "read"),
            ("desktop_ux_data_unwatch", "read"),
            ("desktop_ux_data_call", "mutate"),
            ("desktop_eval_catalog", "read"),
            ("desktop_eval_case_detail", "read"),
            ("desktop_eval_runs_list", "read"),
            ("desktop_eval_run_detail", "read"),
            ("desktop_eval_trial_detail", "read"),
            ("desktop_eval_run_watch", "read"),
            ("desktop_eval_run_unwatch", "read"),
            ("desktop_eval_launch", "mutate"),
            ("desktop_eval_launch_batch", "mutate"),
            ("desktop_eval_cancel", "mutate"),
            ("desktop_plugin_approval_subscribe", "mutate"),
            ("desktop_plugin_approval_unsubscribe", "mutate"),
            ("desktop_workspace_permissions", "read"),
            ("desktop_workspace_permissions_save", "mutate"),
            ("desktop_workspace_permissions_forget_commands", "mutate"),
            ("desktop_session_snapshot", "read"),
            ("desktop_attachment_read", "read"),
            ("desktop_request_attachments", "read"),
            ("desktop_session_context_details", "read"),
            ("desktop_session_live_delta", "read"),
            ("desktop_session_rows", "read"),
            ("desktop_tool_file_changes", "read"),
            ("desktop_session_review", "read"),
            ("desktop_review_undo", "mutate"),
            ("desktop_session_goal", "read"),
            ("desktop_session_reload", "mutate"),
            ("desktop_request_timeline", "read"),
            ("desktop_chat_send", "mutate"),
            ("desktop_pending_queue_edit", "mutate"),
            ("desktop_pending_message_steer", "mutate"),
            ("desktop_goal_control", "mutate"),
            ("desktop_goal_submission_recover", "mutate"),
            ("desktop_goal_submission_resume", "mutate"),
            ("desktop_goal_submission_acknowledge", "mutate"),
            ("desktop_submission_withdraw", "mutate"),
            ("desktop_session_fork_before_message", "mutate"),
            ("desktop_session_rename", "mutate"),
            ("desktop_session_archive", "mutate"),
            ("desktop_mailbox_observe", "read"),
            ("desktop_mailbox_start_request", "mutate"),
            ("desktop_mailbox_dismiss", "mutate"),
            ("desktop_request_retry", "mutate"),
            ("desktop_workspace_list", "read"),
            ("desktop_runtime_remove", "mutate"),
            ("desktop_runtime_rename", "mutate"),
            ("desktop_runtime_invite_create", "mutate"),
            ("desktop_runtime_access_request", "mutate"),
            ("desktop_runtime_access_list", "read"),
            ("desktop_runtime_access_decide", "mutate"),
            ("desktop_home_recover", "mutate"),
            ("desktop_home_recovery_available", "read"),
            ("desktop_operations_snapshot", "read"),
            ("desktop_session_provenance", "read"),
            ("desktop_list_backends_with_health", "read"),
            ("desktop_list_mcp_services_with_health", "read"),
            ("desktop_probe_mcp_service", "read"),
            ("desktop_jobs_list", "read"),
            ("desktop_job_view", "read"),
            ("desktop_interrupt_request", "mutate"),
            ("desktop_job_control", "mutate"),
            ("desktop_process_control", "mutate"),
            ("desktop_background_tool", "mutate"),
            ("desktop_node_config_save", "mutate"),
            ("desktop_default_agent_set", "mutate"),
            ("desktop_config_components_apply", "mutate"),
            ("desktop_config_components_patch", "mutate"),
            ("desktop_agent_save", "mutate"),
            ("desktop_agent_identity_provision", "mutate"),
            ("desktop_skill_save", "mutate"),
            ("desktop_skill_delete", "mutate"),
            ("desktop_skill_file_read", "mutate"),
            ("desktop_task_delete", "mutate"),
            ("desktop_schedule_delete", "mutate"),
            ("desktop_trigger_delete", "mutate"),
            ("desktop_backend_delete", "mutate"),
            ("desktop_inference_profile_delete", "mutate"),
            ("desktop_tools_delete", "mutate"),
            ("desktop_tool_service_delete", "mutate"),
            ("desktop_agent_delete", "mutate"),
            ("desktop_context_delete", "mutate"),
            ("desktop_backend_save", "mutate"),
            ("desktop_backend_rotation_set", "mutate"),
            ("desktop_inference_profile_save", "mutate"),
            ("desktop_tools_save", "mutate"),
            ("desktop_tool_service_save", "mutate"),
            ("desktop_tool_service_test", "mutate"),
            ("desktop_probe_inference_endpoint", "mutate"),
            ("desktop_inference_setup_catalog", "mutate"),
            ("desktop_inference_models_discover", "mutate"),
            ("desktop_inference_model_recommendation", "mutate"),
            ("desktop_inference_backend_recommendation", "mutate"),
            ("desktop_codex_login", "mutate"),
            ("desktop_codex_login_cancel", "mutate"),
            ("desktop_grok_login", "mutate"),
            ("desktop_grok_login_cancel", "mutate"),
            ("desktop_google_login", "mutate"),
            ("desktop_google_login_cancel", "mutate"),
            ("desktop_claude_login", "mutate"),
            ("desktop_claude_login_cancel", "mutate"),
            ("desktop_provider_accounts_list", "read"),
            ("desktop_provider_account_disconnect", "mutate"),
            ("desktop_provider_account_retry_save", "mutate"),
            ("desktop_provider_account_rename", "mutate"),
            ("desktop_provider_account_remove", "mutate"),
            ("desktop_provider_usage_read", "mutate"),
            ("desktop_provider_recovery_plan", "mutate"),
            ("desktop_provider_recovery_apply", "mutate"),
            ("desktop_task_save", "mutate"),
            ("desktop_schedule_save", "mutate"),
            ("desktop_schedule_run", "mutate"),
            ("desktop_trigger_save", "mutate"),
            ("desktop_event_source_save", "mutate"),
            ("desktop_event_source_delete", "mutate"),
            ("desktop_task_run", "mutate"),
            ("desktop_native_e2e_config", "read"),
            ("desktop_native_e2e_status", "mutate"),
        ];
        let kind_by_command: std::collections::BTreeMap<&str, &str> =
            COMMAND_KINDS.iter().copied().collect();
        assert_eq!(
            kind_by_command.len(),
            command_inventory().len(),
            "COMMAND_KINDS must classify every command exactly once"
        );
        for command in command_inventory() {
            let command_kind = *kind_by_command
                .get(command.name.as_str())
                .unwrap_or_else(|| panic!("command {} is unclassified", command.name));
            let set_kind = kinds[&command.permission_set].as_str();
            if set_kind == "read" || set_kind == "mutate" {
                assert_eq!(
                    command_kind, set_kind,
                    "command {} is {} but sits in {} set {}",
                    command.name, command_kind, set_kind, command.permission_set
                );
            }
        }
        let allowed_command_sets: std::collections::BTreeSet<_> = permission_set_inventory()
            .into_iter()
            .filter(|s| s.kind == "read" || s.kind == "mutate" || s.name == "native-e2e")
            .map(|s| s.name)
            .collect();
        for command in command_inventory() {
            assert!(
                allowed_command_sets.contains(&command.permission_set),
                "command {} references unknown/non-grantable set {}",
                command.name,
                command.permission_set
            );
            if command.permission_set == "native-e2e" {
                assert!(
                    command.name.contains("native_e2e"),
                    "native-e2e set must only hold e2e commands, got {}",
                    command.name
                );
            }
        }
    }

    #[test]
    fn command_inventory_is_unique() {
        let mut seen = BTreeSet::new();
        for command in command_inventory() {
            assert!(
                seen.insert(command.name.clone()),
                "duplicate command {}",
                command.name
            );
        }
    }

    #[test]
    fn event_names_remain_distinct() {
        let mut names = BTreeSet::new();
        for event in [
            CLIENT_UPDATED_EVENT,
            CODEX_LOGIN_URL_EVENT,
            GROK_LOGIN_URL_EVENT,
            GOOGLE_LOGIN_URL_EVENT,
            CLAUDE_LOGIN_URL_EVENT,
            MANAGED_SERVER_UPDATED_EVENT,
            APP_QUIT_FAILED_EVENT,
            MANAGED_SERVER_TRAY_START_EVENT,
            MANAGED_SERVER_TRAY_STOP_EVENT,
            PLUGIN_APPROVALS_CHANGED_EVENT,
        ] {
            assert!(
                event.starts_with("desktop://"),
                "unexpected desktop event {event}"
            );
            assert!(names.insert(event), "duplicate desktop event {event}");
        }
    }
}
