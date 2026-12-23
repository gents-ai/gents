#[cfg(test)]
mod conformance {
    use std::collections::BTreeSet;

    use gents_documents::{
        BashMode, BashTools, BuiltInTools, FileToolMode, FileTools, HostTools, SelfConfigTools,
    };
    use gents_protocol::operations::document::OperationActor;
    use gents_protocol::operations::tools::ToolsOperationError;
    use gents_session::agent_operations::grants::OperatorGrants;
    use gents_store::config_client::NodePermission;
    use gents_store::local::tool_permission_projection::tenant_bounded_operation_allowed;
    use gents_store::local::ToolSourcePolicy;
    use serde::{Deserialize, Serialize};

    use crate::builtin::self_config::tools_operation::{
        admit_tenant_tools_save, ToolsActor, ToolsCandidate,
    };
    use crate::surface::{AgentToolSurfaceConfig, ToolCeiling};

    #[derive(Debug, Clone, Copy, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LeanCeilingActor {
        User,
        Agent,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    enum LeanCeilingSaveOutcome {
        Saved,
        RefusedExceedsTenantCeiling,
        RefusedGrantNotHeld,
        RefusedDropsSettings,
    }

    #[test]
    fn tenant_tools_ceiling_matches_lean_across_all_three_consumers() {
        use gents_lean_vocab::families::multi_tenant_tools_ceiling_enforcement as fam;

        let temp_dir = tempfile::tempdir().expect("temp ceiling root");
        let ceiling = ToolCeiling::readwrite(temp_dir.path().to_path_buf());

        fam::replay::<LeanCeilingActor, LeanCeilingSaveOutcome>(|case| {
            let mut stored = gents_documents::tenant_engineer_tools("did:key:node", "tools-a");
            if let Some(sc) = stored.self_config.as_mut() {
                sc.self_config_categories = Some(vec![
                    "agent".to_owned(),
                    "tools".to_owned(),
                    "automation".to_owned(),
                ]);
            }
            let mut candidate = stored.clone();
            candidate.host = Some(HostTools {
                files: case.request_host_files.then_some(FileTools {
                    mode: FileToolMode::ReadWrite,
                    ..Default::default()
                }),
                bash: case.request_host_bash.then_some(BashTools {
                    mode: BashMode::Unrestricted,
                    ..Default::default()
                }),
                ..Default::default()
            });
            candidate.built_ins = Some(BuiltInTools {
                enable_goal_tools: Some(false),
                enable_goal_creation: Some(false),
                enable_session_history_tool: Some(true),
                enable_memory_tool: Some(true),
                memory_recall: None,
                enable_external_import_tool: Some(case.request_external_import),
                enable_schema_tool: Some(case.request_schema_node_wide),
                enable_p2p_tool: Some(case.request_p2p),
                enable_p2p_mutations: Some(false),
                enable_context_budget: Some(false),
            });
            candidate.self_config = Some(SelfConfigTools {
                enable_self_config: Some(true),
                self_config_categories: Some(case.request_categories.clone()),
                self_config_no_lockout: Some(true),
                self_config_preview: Some(true),
                enable_pack_install: Some(case.request_pack_install),
                enable_pack_authority: Some(false),
            });

            // Consumer #1: REAL `admit_tenant_tools_save` production owner.
            let stored_map = serde_json::to_value(&stored)
                .expect("serialize stored tools")
                .as_object()
                .cloned()
                .expect("stored tools map");
            let merged_value = serde_json::to_value(&candidate).expect("serialize candidate tools");
            let merged_map = merged_value
                .as_object()
                .cloned()
                .expect("candidate tools map");
            let groups = vec![
                "host".to_owned(),
                "built_ins".to_owned(),
                "self_config".to_owned(),
            ];
            let mut allow_drop = BTreeSet::new();
            if case.allow_drop_self_config {
                allow_drop.insert("self_config".to_owned());
            }
            let actor = match case.actor {
                LeanCeilingActor::User => OperationActor::User,
                LeanCeilingActor::Agent => OperationActor::Agent,
            };
            let agent_held = OperatorGrants {
                pack_install: case.agent_holds_pack_install,
                policy: case.agent_holds_policy,
                ..Default::default()
            };
            let save_result = admit_tenant_tools_save(
                case.is_node_admin,
                &ToolsActor {
                    actor,
                    agent_held,
                    holds_catalog: case.is_node_admin,
                    installed: None,
                },
                ToolsCandidate {
                    groups: &groups,
                    allow_drop: &allow_drop,
                    shared_acknowledged: true,
                    stored: Some(&stored_map),
                    merged: &merged_map,
                    agents: &[],
                    own_control: Ok(()),
                },
            )
            .expect("admit_tenant_tools_save");
            let save_outcome = match &save_result {
                Ok(()) => LeanCeilingSaveOutcome::Saved,
                Err(ToolsOperationError::ExceedsTenantCeiling { .. }) => {
                    LeanCeilingSaveOutcome::RefusedExceedsTenantCeiling
                }
                Err(ToolsOperationError::GrantNotHeld { .. }) => {
                    LeanCeilingSaveOutcome::RefusedGrantNotHeld
                }
                Err(ToolsOperationError::DropsSettings { .. }) => {
                    LeanCeilingSaveOutcome::RefusedDropsSettings
                }
                Err(other) => {
                    panic!(
                        "case {}: unexpected ToolsOperationError from admit_tenant_tools_save: {other}",
                        case.name
                    );
                }
            };

            // Consumer #2: REAL `AgentToolSurfaceConfig::from_tools_documents_for_tier`
            // production runtime surface + `explain_with_runtime` menu.
            let surface = AgentToolSurfaceConfig::from_tools_documents_for_tier(
                "eng-a",
                &candidate,
                &[],
                &[],
                &ceiling,
                Vec::new(),
                !case.is_node_admin,
            )
            .expect("build tool surface for tier");
            let tool_names = surface
                .explain_with_runtime(false, "eng-a", &Default::default())
                .tool_names;

            let effective_host_bash = tool_names.iter().any(|name| name == "bash");
            let effective_host_files = tool_names.iter().any(|name| name == "read");
            let effective_p2p = surface.static_policy().p2p_read;
            let effective_external_import = surface.static_policy().external_import;
            let effective_pack_install = surface.self_config_config().enable_pack_install;
            let effective_categories = case
                .request_categories
                .iter()
                .filter(|cat| {
                    surface
                        .self_config_config()
                        .categories
                        .contains(cat.as_str())
                })
                .cloned()
                .collect::<Vec<_>>();
            let effective_provider_limits = if case.request_provider_limits {
                surface.self_config_config().enabled
                    && surface.self_config_config().categories.contains("backend")
            } else {
                false
            };

            // Consumer #3: REAL `ToolCeiling::node_operation_sources` +
            // `tenant_bounded_operation_allowed` (the exact production pair
            // called inside `ToolPermissionProjection::build_evaluated_agent`).
            let tenant_bounded = !case.is_node_admin;
            let projected_sources = ceiling
                .node_operation_sources(&merged_value, &[])
                .expect("compute node operation sources");
            let projects_schema_change = projected_sources.iter().any(|source| {
                source.permission == NodePermission::CollectionPatch
                    && (!tenant_bounded || tenant_bounded_operation_allowed(source))
            });
            // `ToolPermissionProjection::reconcile_tool_sources_full` revokes
            // every previously-projected permission not in `desired` outside
            // `AgentBaseline` (`CollectionPatch` is not in `AgentBaseline`).
            let revokes_stale_schema_change = !projects_schema_change;

            fam::CeilingCaseOutcome {
                save_outcome,
                effective_host_bash,
                effective_host_files,
                effective_p2p,
                effective_external_import,
                effective_provider_limits,
                effective_pack_install,
                effective_categories,
                projects_schema_change,
                revokes_stale_schema_change,
            }
        });
    }
}
