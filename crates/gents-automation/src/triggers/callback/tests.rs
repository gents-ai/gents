use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use gents_session::workspace::{
    action_plan_canonical_json, emit_create_workspace_plan, execute_create_workspace_plan,
    parse_action_plan_json, ActionJournalEntry, ActionJournalState, CreateWorkspaceAction,
    CreationPolicy, HostAction, HostExecutorContext, MemoryWorkspaceDocuments,
    RepositoryPlacementRef, WorkspaceAdapterKind, WorkspaceDocuments, CAP_CLONE_ARTIFACTS,
    CAP_CREATE_WORKSPACE, CAP_OBSERVE_DIRTY_BASE,
};

use super::claim::invocation_is_claimable;
use super::planner::{
    compute_module_id, fixture_create_workspace_artifact, invoke_plugin_planner, plan_from_module,
    validate_callback_module, CallbackModuleLimits, MAX_ARTIFACT_BYTES,
};
use super::run::{
    apply_planner_deny, can_emit_callback_result, can_start_executing, decode_journal,
    emit_plan_from_source, plan_from_callback, resolve_action_plan,
    resolve_action_plan_with_module,
};
use super::{
    documents::create_callback_result_mutation, documents::succeeded_missing_result,
    documents::succeeded_repair_cutoff, documents::update_invocation_mutation,
    documents::CallbackInvocationDoc, documents::CallbackResultDoc,
};
use super::{
    LIFECYCLE_DENIED, LIFECYCLE_FAILED, LIFECYCLE_PENDING, LIFECYCLE_RUNNING, LIFECYCLE_SUCCEEDED,
};
use gents_documents::callback::validate_callback_binding;
use gents_documents::callback_secret_fields::{
    reject_secret_bearing_callback_fields, strip_secret_fields,
};
use gents_documents::{CallbackBinding as CallbackBindingDoc, CallbackModule as CallbackModuleDoc};
use gents_store::test_support::{fixture_agent_access, fixture_agent_did, FIXTURE_AGENT_NONCE};

fn binding() -> CallbackBindingDoc {
    serde_json::from_value(json!({"binding_id":"bind-1","node_did":"did:key:zWriter","agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),"event_source_id":"events","callback_id":"cb-1","input_fields":["work_unit_id","repository_id","base_sha","branch","owned_files"]})).unwrap()
}
fn callback() -> gents_documents::Callback {
    serde_json::from_value(json!({"callback_id":"cb-1","node_did":"did:key:zWriter","handler":{"kind":"built_in","emitter":"create_workspace", "workspace_agents": {"writer_agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE), "integrator_agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE)}},"capabilities":["create_workspace","observe_dirty_base","clone_artifacts"]})).unwrap()
}

fn test_workspace_agents() -> gents_documents::WorkspaceAgentSelection {
    gents_documents::WorkspaceAgentSelection {
        writer_agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        integrator_agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        readers: Vec::new(),
    }
}

fn sample_result(result_id: &str, invocation_id: &str, owner_node_did: &str) -> CallbackResultDoc {
    CallbackResultDoc {
        result_id: result_id.to_owned(),
        invocation_id: invocation_id.to_owned(),
        binding_id: None,
        agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        owner_node_did: owner_node_did.to_owned(),
        workspace_id: None,
        work_unit_id: None,
        caused_by_correlation: None,
        created_at: None,
        route: Default::default(),
    }
}

fn sample_invocation(
    invocation_id: &str,
    owner_node_did: &str,
    source_doc_id: &str,
) -> CallbackInvocationDoc {
    CallbackInvocationDoc {
        invocation_id: invocation_id.to_owned(),
        agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        owner_node_did: owner_node_did.to_owned(),
        callback_id: "cb-1".into(),
        configuration_generation: None,
        claimed_callback: None,
        input: json!({}),
        origin: gents_documents::CallbackInvocationOrigin::Event {
            binding_id: "bind-1".into(),
            source_collection: "WorkUnit".into(),
            source_doc_id: source_doc_id.to_owned(),
            source_version: Some("created".into()),
        },
        caused_by_correlation: None,
        idempotency_key: format!("bind-1:{source_doc_id}:created"),
        lifecycle_state: LIFECYCLE_PENDING.into(),
        attempts: Some(0),
        action_plan: None,
        action_journal: None,
        error: None,
        claimed_at: None,
        created_at: None,
    }
}

#[test]
fn workspace_agent_selection_is_configured_and_frozen() {
    use gents_store::identity::NodeIdentity;
    let directory = tempfile::tempdir().unwrap();
    let node =
        gents_store::identity::KeyIdentity::load_or_create(directory.path().join("node.key"), None)
            .unwrap();
    let writer = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("writer.key"),
        None,
    )
    .unwrap();
    let integrator = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("integrator.key"),
        None,
    )
    .unwrap();
    let source = json!({"work_unit_id":"unit", "repository_id":"repo", "base_sha":"base", "branch":"topic",
        "owned_files":["src/a.rs"], "writer_agent_did":node.did(), "integrator_agent_did":node.did()});
    let agents = [
        ("writer", writer.did()),
        ("integrator", integrator.did()),
        ("node", node.did()),
        ("", ""),
    ];
    let did = |name: &str| {
        agents
            .iter()
            .find(|(modeled, _)| *modeled == name)
            .unwrap_or_else(|| panic!("unknown modeled Agent {name}"))
            .1
    };
    let modeled = |did: Option<&str>| {
        did.map(|did| {
            agents
                .iter()
                .find(|(_, held)| *held == did)
                .unwrap_or_else(|| panic!("unknown frozen Agent {did}"))
                .0
                .to_owned()
        })
    };
    for case in gents_lean_vocab::families::workspace_and_file_requests_agent_selection::cases() {
        let selection = case
            .input
            .configured
            .as_ref()
            .map(|configured| (did(&configured.writer), did(&configured.integrator)));
        let mut configured = callback();
        configured.node_did = node.did().into();
        configured.handler = gents_documents::CallbackHandler::BuiltIn {
            emitter: gents_documents::BuiltInCallback::CreateWorkspace,
            workspace_agents: selection.map(|(writer, integrator)| {
                gents_documents::WorkspaceAgentSelection {
                    writer_agent_did: writer.into(),
                    integrator_agent_did: integrator.into(),
                    readers: vec![gents_documents::WorkspaceReaderSelection {
                        agent_did: integrator.into(),
                    }],
                }
            }),
        };
        let plan = plan_from_callback(&configured, &source, None);
        let frozen = plan.as_ref().ok().map(|plan| {
            let HostAction::CreateWorkspace(action) = &plan.actions[0] else {
                panic!("workspace plan")
            };
            (
                modeled(action.writer_agent_did.as_deref()),
                modeled(action.integrator_agent_did.as_deref()),
            )
        });
        let (writer_frozen, integrator_frozen) = frozen.unwrap_or((None, None));
        case.check(
            gents_lean_vocab::families::workspace_and_file_requests_agent_selection::AgentSelectionOutput {
                accepted: plan.is_ok(),
                writer: writer_frozen,
                integrator: integrator_frozen,
            },
        );
        if let Ok(plan) = plan {
            let HostAction::CreateWorkspace(action) = &plan.actions[0] else {
                panic!("workspace plan")
            };
            let (_, configured_integrator) = selection.unwrap();
            assert!(action.writer_agent_doc_id.is_none());
            assert_eq!(action.readers.len(), 1);
            assert_eq!(action.readers[0].agent_did, configured_integrator);
            assert!(action.readers[0].agent_doc_id.is_none());
            let claimed_handler = configured.handler.clone();
            let mut invocation = CallbackInvocationDoc {
                agent_did: writer.did().into(),
                callback_id: configured.callback_id.clone(),
                claimed_callback: Some(serde_json::to_string(&configured).unwrap()),
                input: source.clone(),
                origin: gents_documents::CallbackInvocationOrigin::Event {
                    binding_id: "binding".into(),
                    source_collection: "Work".into(),
                    source_doc_id: "source".into(),
                    source_version: None,
                },
                idempotency_key: "id".into(),
                lifecycle_state: LIFECYCLE_RUNNING.into(),
                attempts: Some(1),
                action_plan: Some(action_plan_canonical_json(&plan).unwrap()),
                ..sample_invocation("invocation", node.did(), "source")
            };
            configured.handler = gents_documents::CallbackHandler::BuiltIn {
                emitter: gents_documents::BuiltInCallback::CreateWorkspace,
                workspace_agents: None,
            };
            let claimed: gents_documents::Callback =
                serde_json::from_str(invocation.claimed_callback.as_deref().unwrap()).unwrap();
            assert_eq!(claimed.handler, claimed_handler);
            assert_eq!(
                resolve_action_plan(&invocation, &configured, &source).unwrap(),
                plan
            );
            invocation.action_plan = None;
            assert!(resolve_action_plan(&invocation, &configured, &source).is_err());
        }
    }
}

#[nuclei::test]
async fn workspace_agent_selection_binds_visible_physical_targets() -> anyhow::Result<()> {
    use gents_store::identity::NodeIdentity;
    let db = test_node("workspace-targets").await;
    let node = db.node.clone();
    let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    let creator_binding = gents_store::identity::provision_agent_identity(&runtime)?;
    let writer_binding = gents_store::identity::provision_agent_identity(&runtime)?;
    let integrator_binding = gents_store::identity::provision_agent_identity(&runtime)?;
    let creator = gents_store::identity::resolve_agent_identity(&runtime, &creator_binding)?;
    let admin =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), runtime.did().parse()?);
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
        gents_store::config_client::NodePermission::CollectionGet,
    ] {
        admin
            .grant_node_permission(&creator.did().parse()?, permission)
            .await?;
    }
    let mut docs = Vec::new();
    for binding in [&writer_binding, &integrator_binding] {
        let response = admin.write("test.workspace.target", &format!(r#"mutation {{ create_Agent(input: {{node_did: "{}", agent_did: "{}", creation_nonce: "{}", enabled: true}}) {{_docID}} }}"#,
            runtime.did(), binding.agent_did, binding.creation_nonce)).await?;
        docs.push(gents_store::graphql::created_doc_id(&response, "Agent")?);
    }
    admin
        .add_actor_relationship("Agent", &docs[0], "reader", &creator.did().parse()?)
        .await?;
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        creator.did().parse()?,
        creator.as_ref(),
    )?;
    let mut configured = callback();
    configured.node_did = runtime.did().into();
    configured.handler = gents_documents::CallbackHandler::BuiltIn {
        emitter: gents_documents::BuiltInCallback::CreateWorkspace,
        workspace_agents: Some(gents_documents::WorkspaceAgentSelection {
            writer_agent_did: writer_binding.agent_did.clone(),
            integrator_agent_did: integrator_binding.agent_did.clone(),
            readers: vec![gents_documents::WorkspaceReaderSelection {
                agent_did: integrator_binding.agent_did.clone(),
            }],
        }),
    };
    let source = json!({"work_unit_id":"unit", "repository_id":"repo", "base_sha":"base", "branch":"topic", "owned_files":["src/a.rs"]});
    let mut plan = plan_from_callback(&configured, &source, None).unwrap();
    assert!(
        super::run::bind_workspace_agent_documents(&access, runtime.did(), &mut plan)
            .await
            .is_err()
    );
    admin
        .add_actor_relationship("Agent", &docs[1], "reader", &creator.did().parse()?)
        .await?;
    super::run::bind_workspace_agent_documents(&access, runtime.did(), &mut plan).await?;
    let HostAction::CreateWorkspace(action) = &plan.actions[0] else {
        panic!("workspace plan")
    };
    assert_eq!(
        action.writer_agent_doc_id.as_deref(),
        Some(docs[0].as_str())
    );
    assert_eq!(
        action.integrator_agent_doc_id.as_deref(),
        Some(docs[1].as_str())
    );
    assert_eq!(
        action.readers[0].agent_doc_id.as_deref(),
        Some(docs[1].as_str())
    );
    node.shutdown().await?;
    Ok(())
}

fn journal_state(state: &str) -> ActionJournalState {
    match state {
        "validated" => ActionJournalState::Validated,
        "executing" => ActionJournalState::Executing,
        "effect_observed" => ActionJournalState::EffectObserved,
        "result_docs_written" => ActionJournalState::ResultDocsWritten,
        "interrupted" => ActionJournalState::Interrupted,
        other => panic!("unknown journal state {other}"),
    }
}

fn state_name(state: ActionJournalState) -> String {
    match state {
        ActionJournalState::Validated => "validated",
        ActionJournalState::Executing => "executing",
        ActionJournalState::EffectObserved => "effect_observed",
        ActionJournalState::ResultDocsWritten => "result_docs_written",
        ActionJournalState::Interrupted => "interrupted",
    }
    .to_owned()
}

fn numbered_journal(states: &[String]) -> Vec<ActionJournalEntry> {
    states
        .iter()
        .enumerate()
        .map(|(index, state)| ActionJournalEntry::new(index as u32, journal_state(state)))
        .collect()
}

fn journal_wire(
    journal: &[ActionJournalEntry],
) -> Vec<gents_lean_vocab::families::contracts_callback_recovery::ActionJournalEntry<String>> {
    journal
        .iter()
        .map(
            |entry| gents_lean_vocab::families::contracts_callback_recovery::ActionJournalEntry {
                index: u64::from(entry.index),
                state: state_name(entry.state),
            },
        )
        .collect()
}

#[test]
fn generated_recovery_matches_runtime_owners() {
    gents_lean_vocab::families::contracts_callback_recovery::replay::<String, String>(|case| {
        let journal = numbered_journal(&case.journal);
        let (state, recovered) = match gents_session::workspace::recover_running(&journal) {
            Some(failed) => (LIFECYCLE_FAILED, failed),
            None => (LIFECYCLE_RUNNING, journal.clone()),
        };
        gents_lean_vocab::families::contracts_callback_recovery::RecoveryOutput {
            post_state: state.to_owned(),
            post_journal: journal_wire(&recovered),
            retry_allowed_after: gents_session::workspace::retry_allowed(
                state,
                &recovered,
                case.attempts as u32,
                case.max_attempts as u32,
            ),
        }
    });
}

#[test]
fn generated_denial_matches_runtime_owners() {
    gents_lean_vocab::families::contracts_callback_denial::replay::<String, String>(|case| {
        let journal = numbered_journal(&case.journal);
        let mut denied = CallbackInvocationDoc {
            origin: gents_documents::CallbackInvocationOrigin::Event {
                binding_id: "bind-1".into(),
                source_collection: "WorkUnit".into(),
                source_doc_id: "doc-1".into(),
                source_version: None,
            },
            idempotency_key: "bind-1:doc-1".into(),
            lifecycle_state: LIFECYCLE_RUNNING.into(),
            attempts: Some(case.attempts as i64),
            action_journal: Some(serde_json::to_string(&journal).unwrap()),
            ..sample_invocation("inv-1", "did:key:zWriter", "doc-1")
        };
        apply_planner_deny(&mut denied, "callback is disabled");
        let denied_journal = decode_journal(denied.action_journal.as_deref()).unwrap();
        gents_lean_vocab::families::contracts_callback_denial::DenialOutput {
            retry_allowed_after_deny: gents_session::workspace::retry_allowed(
                &denied.lifecycle_state,
                &denied_journal,
                case.attempts as u32,
                case.max_attempts as u32,
            ),
            deny_post_state: denied.lifecycle_state,
            deny_post_journal: denied_journal
                .iter()
                .map(|entry| {
                    gents_lean_vocab::families::contracts_callback_denial::ActionJournalEntry {
                        index: u64::from(entry.index),
                        state: state_name(entry.state),
                    }
                })
                .collect(),
        }
    });
}

#[test]
fn executing_action_waits_for_prior_result_docs() {
    let illegal = vec![
        ActionJournalEntry::new(0, ActionJournalState::Validated),
        ActionJournalEntry::new(1, ActionJournalState::Executing),
    ];
    assert!(!can_start_executing(&illegal, 1));

    let legal = vec![
        ActionJournalEntry::new(0, ActionJournalState::ResultDocsWritten),
        ActionJournalEntry::new(1, ActionJournalState::Executing),
    ];
    assert!(can_start_executing(&legal, 1));
    assert!(can_start_executing(&[], 0));
}

#[test]
fn callback_result_requires_succeeded_complete_journal_and_docs() {
    let journal = vec![ActionJournalEntry::new(
        0,
        ActionJournalState::ResultDocsWritten,
    )];
    let workspace = gents_session::workspace::IsolatedWorkspaceDoc {
        path_capability: gents_session::workspace::WorkspacePathCapability::exact_paths(Vec::new())
            .unwrap(),
        workspace_id: "ws-1".into(),
        work_unit_id: "unit-1".into(),
        repository_id: "repo-1".into(),
        base_sha: "abc".into(),
        branch: "topic".into(),
        creation_policy: "git_worktree_diff".into(),
        adapter: "git_worktree".into(),
        owner_node_did: "deploy-1".into(),
        writer_principal: "did:key:zW".into(),
        integrator_principal: "did:key:zI".into(),
        instruction_manifest: "{}".into(),
        seal_hash: None,
        lifecycle_state: "ready".into(),
        caused_by_invocation_id: "inv-1".into(),
        caused_by_correlation: "corr-1".into(),
        route: Default::default(),
    };
    let placement = gents_session::workspace::WorkspacePlacementDoc {
        workspace_id: "ws-1".into(),
        owner_node_did: "deploy-1".into(),
        host_path: "/tmp/ws".into(),
        repository_placement_id: "repo-1".into(),
        adapter: "git_worktree".into(),
        adapter_version: "gents-workspace-adapter/1".into(),
        dirty_base: false,
        dirty_base_summary: String::new(),
        provisioning_state: "{}".into(),
        observed_tree_hash: "tree".into(),
    };
    assert!(!can_emit_callback_result(
        LIFECYCLE_RUNNING,
        &journal,
        Some(&workspace),
        Some(&placement)
    ));
    assert!(!can_emit_callback_result(
        LIFECYCLE_SUCCEEDED,
        &[],
        Some(&workspace),
        Some(&placement)
    ));
    assert!(!can_emit_callback_result(
        LIFECYCLE_SUCCEEDED,
        &journal,
        None,
        Some(&placement)
    ));
    assert!(!can_emit_callback_result(
        LIFECYCLE_SUCCEEDED,
        &journal,
        Some(&workspace),
        None
    ));
    assert!(can_emit_callback_result(
        LIFECYCLE_SUCCEEDED,
        &journal,
        Some(&workspace),
        Some(&placement)
    ));
}

#[test]
fn non_owner_does_not_claim_invocation_or_workspace_request() {
    let invocation = sample_invocation("inv-1", "deploy-owner", "doc-1");
    assert!(!invocation_is_claimable("deploy-replica", &invocation));
    assert!(invocation_is_claimable("deploy-owner", &invocation));
}

#[test]
fn apply_rejects_secret_bearing_source_fields() {
    let mut secret = binding();
    secret.input_fields = vec!["work_unit_id".into(), "api_token".into()];
    assert!(validate_callback_binding(&secret).is_err());
    assert!(validate_callback_binding(&binding()).is_ok());
    let stripped = strip_secret_fields(json!({"branch": "topic", "api_token": "secret"}));
    assert_eq!(stripped["branch"], "topic");
    assert!(stripped.get("api_token").is_none());
}

#[test]
fn apply_rejects_secret_bearing_filter_fields() {
    let error = reject_secret_bearing_callback_fields(
        "bind-1",
        Some(r#"{ api_token: { _eq: "x" } }"#),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("secret-bearing"), "{error}");
    assert!(reject_secret_bearing_callback_fields(
        "bind-1",
        Some(r#"{ work_unit_id: { _eq: "TOKEN" } }"#),
        None
    )
    .is_ok());
}

#[test]
fn succeeded_without_result_repair_is_windowed_and_batched() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-08-21T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert_eq!(succeeded_repair_cutoff(now), "2026-08-20T12:00:00Z");

    let row = |id: &str| CallbackInvocationDoc {
        lifecycle_state: LIFECYCLE_SUCCEEDED.into(),
        attempts: Some(1),
        ..sample_invocation(id, "deploy-1", id)
    };
    let missing = succeeded_missing_result(
        vec![row("inv-ok"), row("inv-gap")],
        &["inv-ok".to_string()].into_iter().collect(),
    );
    assert_eq!(
        missing
            .iter()
            .map(|row| row.invocation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["inv-gap"]
    );
}

#[test]
fn callback_handler_accepts_module_and_rejects_mixed_handlers() {
    let mut value = serde_json::to_value(callback()).unwrap();
    value["handler"] = json!({"kind":"module","module_id":"module-1"});
    assert!(serde_json::from_value::<gents_documents::Callback>(value.clone()).is_ok());
    value["handler"]["emitter"] = json!("create_workspace");
    assert!(serde_json::from_value::<gents_documents::Callback>(value).is_err());
}

#[test]
fn recovery_reuses_stored_action_plan() {
    let source = json!({
        "owned_files": [],
        "work_unit_id": "unit-1",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic",
        "workspace_id": "ws-stored"
    });
    let plan = emit_plan_from_source(&callback(), &source).unwrap();
    let mut invocation = CallbackInvocationDoc {
        lifecycle_state: LIFECYCLE_RUNNING.into(),
        attempts: Some(1),
        action_plan: Some(serde_json::to_string(&plan).unwrap()),
        action_journal: Some(
            serde_json::to_string(&[ActionJournalEntry::new(0, ActionJournalState::Executing)])
                .unwrap(),
        ),
        ..sample_invocation("inv-1", "deploy-1", "doc-1")
    };
    let mutated = json!({
        "owned_files": ["other.md"],
        "work_unit_id": "unit-OTHER",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic-OTHER",
        "workspace_id": "ws-mutated"
    });
    let resolved = resolve_action_plan(&invocation, &callback(), &mutated).unwrap();
    match &resolved.actions[0] {
        gents_session::workspace::HostAction::CreateWorkspace(action) => {
            assert_eq!(action.workspace_id, "ws-stored");
            assert_eq!(
                action.path_capability,
                gents_session::workspace::WorkspacePathCapability::exact_paths(Vec::new()).unwrap(),
                "recovery cannot expand the stored manifest from changed source content"
            );
            assert_eq!(action.branch, "topic");
        }
        gents_session::workspace::HostAction::SealWorkspace(_)
        | gents_session::workspace::HostAction::FreezeWorkspaceBase(_)
        | gents_session::workspace::HostAction::IntegrateWorkspace(_)
        | gents_session::workspace::HostAction::CleanupWorkspace(_) => {
            panic!("expected create_workspace")
        }
    }
    invocation.action_plan = None;
    let missing = resolve_action_plan(&invocation, &callback(), &mutated).unwrap_err();
    assert!(missing.contains("missing stored ActionPlan"), "{missing}");
}

#[test]
fn wasm_recovery_reuses_stored_plan_without_reloading_module() {
    let source = json!({
        "owned_files": [],
        "work_unit_id": "unit-1",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic",
        "workspace_id": "ws-stored"
    });
    let plan = emit_plan_from_source(&callback(), &source).unwrap();
    let journal = vec![ActionJournalEntry::new(0, ActionJournalState::Executing)];
    let invocation = CallbackInvocationDoc {
        lifecycle_state: LIFECYCLE_RUNNING.into(),
        attempts: Some(1),
        action_plan: Some(action_plan_canonical_json(&plan).unwrap()),
        action_journal: Some(serde_json::to_string(&journal).unwrap()),
        ..sample_invocation("inv-wasm-recover", "deploy-1", "doc-1")
    };
    let mut module_binding = callback();
    module_binding.handler = gents_documents::CallbackHandler::Module {
        module_id: "mod-gone".into(),
        workspace_agents: Some(test_workspace_agents()),
    };
    let mutated = json!({
        "owned_files": ["other.md"],
        "work_unit_id": "unit-OTHER",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic-OTHER",
        "workspace_id": "ws-mutated"
    });
    let resolved =
        resolve_action_plan_with_module(&invocation, &module_binding, &mutated, None).unwrap();
    match &resolved.actions[0] {
        gents_session::workspace::HostAction::CreateWorkspace(action) => {
            assert_eq!(action.workspace_id, "ws-stored");
            assert_eq!(
                action.path_capability,
                gents_session::workspace::WorkspacePathCapability::exact_paths(Vec::new()).unwrap(),
                "recovery cannot expand the stored manifest from changed source content"
            );
        }
        gents_session::workspace::HostAction::SealWorkspace(_)
        | gents_session::workspace::HostAction::FreezeWorkspaceBase(_)
        | gents_session::workspace::HostAction::IntegrateWorkspace(_)
        | gents_session::workspace::HostAction::CleanupWorkspace(_) => {
            panic!("expected create_workspace")
        }
    }
    let mut denied = invocation.clone();
    apply_planner_deny(&mut denied, "CallbackModule mod-gone not found");
    assert_eq!(denied.lifecycle_state, LIFECYCLE_FAILED);
    assert_eq!(
        denied.action_journal,
        Some(
            serde_json::to_string(&[ActionJournalEntry::new(0, ActionJournalState::Interrupted)])
                .unwrap()
        )
    );
    assert_eq!(denied.action_plan, invocation.action_plan);
    assert!(denied.error.as_deref().unwrap().contains("mod-gone"));

    let mut pre_exec = invocation.clone();
    pre_exec.action_journal = Some("[]".into());
    pre_exec.action_plan = None;
    apply_planner_deny(&mut pre_exec, "CallbackModule missing");
    assert_eq!(pre_exec.lifecycle_state, LIFECYCLE_DENIED);
    assert_eq!(pre_exec.action_journal.as_deref(), Some("[]"));
}

#[test]
fn builtin_emitter_accepts_assignment_and_base_revision_aliases() {
    let source = json!({
        "owned_files": [],
        "assignment_id": "cluster:patch",
        "repository_id": "defending_code",
        "base_revision": "abc123"
    });
    let plan = emit_plan_from_source(&callback(), &source).expect("plan");
    match &plan.actions[0] {
        gents_session::workspace::HostAction::CreateWorkspace(action) => {
            assert_eq!(action.work_unit_id, "cluster:patch");
            assert_eq!(action.base_sha, "abc123");
            assert_eq!(action.branch, "gents/cluster-patch");
            assert_eq!(action.workspace_id, "cluster:patch");
        }
        _ => panic!("expected create_workspace"),
    }
}

#[test]
fn builtin_emitter_builds_create_workspace_plan() {
    let source = json!({
        "owned_files": [],
        "work_unit_id": "unit-1",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic",
        "workspace_id": "ws-1"
    });
    let plan = emit_plan_from_source(&callback(), &source).expect("plan");
    let encoded = serde_json::to_string(&plan).unwrap();
    assert!(!encoded.contains("host_path"));
    assert_eq!(plan.abi, 1);
    match &plan.actions[0] {
        gents_session::workspace::HostAction::CreateWorkspace(action) => {
            assert_eq!(action.workspace_id, "ws-1");
            assert_eq!(action.work_unit_id, "unit-1");
        }
        gents_session::workspace::HostAction::SealWorkspace(_)
        | gents_session::workspace::HostAction::FreezeWorkspaceBase(_)
        | gents_session::workspace::HostAction::IntegrateWorkspace(_)
        | gents_session::workspace::HostAction::CleanupWorkspace(_) => {
            panic!("expected create_workspace")
        }
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct GitFixture {
    _root: TempDir,
    repo: PathBuf,
    base_sha: String,
}

impl GitFixture {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        gents_session::workspace::init_test_repo(&repo, &["-b", "main"]);
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "init"]);
        let base_sha = git(&repo, &["rev-parse", "HEAD"]);
        Self {
            _root: root,
            repo,
            base_sha,
        }
    }
}

#[test]
fn callback_result_only_after_workspace_docs_are_durable() {
    let fx = GitFixture::new();
    let mut docs = MemoryWorkspaceDocuments::default();
    let action = CreateWorkspaceAction {
        writer_agent_did: None,
        writer_agent_doc_id: None,
        integrator_agent_did: None,
        integrator_agent_doc_id: None,
        readers: Vec::new(),
        path_capability: gents_session::workspace::WorkspacePathCapability::exact_paths(Vec::new())
            .unwrap(),
        workspace_id: "ws-result".into(),
        work_unit_id: "unit-1".into(),
        repository_id: "repo-1".into(),
        base_sha: fx.base_sha.clone(),
        branch: "topic-result".into(),
        creation_policy: CreationPolicy::GitWorktreeDiff,
        adapter: WorkspaceAdapterKind::GitWorktree,
        clone_artifacts: None,
    };
    let plan = emit_create_workspace_plan(action);
    let caps: BTreeSet<String> = [CAP_CREATE_WORKSPACE, CAP_OBSERVE_DIRTY_BASE]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut journal = Vec::new();
    assert!(!can_emit_callback_result(
        LIFECYCLE_RUNNING,
        &journal,
        docs.load_isolated_workspace("ws-result").unwrap().as_ref(),
        docs.load_placement("ws-result").unwrap().as_ref(),
    ));

    let mut ctx = HostExecutorContext {
        provenance: gents_session::workspace::WorkspaceProvenance {
            owner_node_did: "deploy-1".into(),
            writer_principal: "did:key:zW".into(),
            integrator_principal: "did:key:zI".into(),
            caused_by_invocation_id: "inv-1".into(),
            caused_by_correlation: "corr-1".into(),
            route: Default::default(),
        },
        repository: RepositoryPlacementRef {
            repository_id: "repo-1".into(),
            owner_node_did: "deploy-1".into(),
            host_path: fx.repo.clone(),
            enabled: true,
        },
        ceiling: fx.repo.parent(),
        capabilities: caps,
        documents: &mut docs,
    };
    let outcome = execute_create_workspace_plan(&plan, &mut journal, &mut ctx).expect("provision");
    assert_eq!(
        journal.last().map(|entry| entry.state),
        Some(ActionJournalState::ResultDocsWritten)
    );
    assert!(!can_emit_callback_result(
        LIFECYCLE_RUNNING,
        &journal,
        Some(&outcome.workspace),
        Some(&outcome.placement)
    ));
    assert!(can_emit_callback_result(
        LIFECYCLE_SUCCEEDED,
        &journal,
        Some(&outcome.workspace),
        Some(&outcome.placement)
    ));
}

async fn test_node(name: &str) -> gents_store::test_support::TestStore {
    super::test_node_builder(name).await
}

#[nuclei::test]
async fn workspace_reads_keep_the_held_agent_actor() {
    let db = test_node("workspace-reads").await;
    let node = db.node.clone();
    let node_did = db.node_identity.did();
    super::seed_test_agent(&node, node_did).await;
    let agent_did = fixture_agent_did(FIXTURE_AGENT_NONCE);
    let agent_access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let node_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node_did).unwrap(),
    );
    let empty_access = gents_store::config_client::ConfigAccess::graphql_as(
        "http://127.0.0.1:1/api/v0/graphql",
        "",
    );
    for case in gents_lean_vocab::families::workspace_and_file_requests_callback_actor::cases() {
        let access = match case.input.access_actor.as_str() {
            "agent" => &agent_access,
            "node" => &node_access,
            "" => &empty_access,
            actor => panic!("unknown modeled actor {actor}"),
        };
        let selected = if case.input.selected_agent.is_empty() {
            ""
        } else {
            &agent_did
        };
        let documents = super::documents::load_memory_workspace_docs(
            access,
            "missing-workspace",
            node_did,
            selected,
        )
        .await;
        let repository = super::documents::load_repository_placement(
            access,
            "missing-repository",
            node_did,
            selected,
        )
        .await;
        case.check(
            gents_lean_vocab::families::workspace_and_file_requests_callback_actor::CallbackActorOutput {
                expected: documents.is_ok(),
                workspace_loaded: documents.is_ok(),
                repository_loaded: repository.is_ok(),
            },
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn first_seen_source_create_materializes_owner_invocation() {
    let db = test_node("first-seen-source").await;
    let node = db.node.clone();
    let owner_node_did = db.node_identity.did().to_owned();
    super::seed_test_agent(&node, &owner_node_did).await;
    node.add_collection(
        r#"
        type WorkUnit {
            work_unit_id: String
            owned_files: String
            repository_id: String
            base_sha: String
            branch: String
        }
        "#,
    )
    .await
    .expect("WorkUnit schema");

    super::seed_test_configuration(&node, &owner_node_did, vec![
        (gents_store::collection::Collection::Callback, json!({"callback_id":"cb-scan","handler":{"kind":"built_in","emitter":"create_workspace"},
            "capabilities":["create_workspace","observe_dirty_base"],"enabled":true})),
        (gents_store::collection::Collection::EventSource, json!({"event_source_id":"events-scan","source_collection":"WorkUnit","event_kind":"created"})),
        (gents_store::collection::Collection::CallbackBinding, json!({"binding_id":"bind-scan","agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),
            "event_source_id":"events-scan","callback_id":"cb-scan",
            "input_fields":["work_unit_id","repository_id","base_sha","branch","owned_files"],"enabled":true})),
    ]).await;

    let held = gents_store::config_client::ConfigApplyTxn::begin_local(&node, None)
        .await
        .unwrap();
    let source = nuclei::time::timeout(
        std::time::Duration::from_secs(5),
        super::documents::load_event_source(&node, "events-scan", &owner_node_did),
    )
    .await
    .expect("callback configuration lookup must not wait for the mutation gate")
    .unwrap()
    .expect("configured event source");
    assert_eq!(source.event_source_id, "events-scan");
    held.discard().await.unwrap();

    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine = super::CallbackEngine::new(node.clone(), owner_node_did.clone(), None, cancel);
    engine.snapshots = Some(super::test_snapshot());
    engine.reconcile_bindings().await;

    let create = r#"mutation {
        create_WorkUnit(input: {
            work_unit_id: "unit-scan",
            owned_files: "[]",
            repository_id: "repo-1",
            base_sha: "abc",
            branch: "topic"
        }) { _docID }
    }"#;
    let created = node.execute(create).await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let doc_id = gents_store::graphql::single_mutation_document(&created, "create_WorkUnit")
        .unwrap()
        .and_then(|row| row.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .expect("WorkUnit doc id")
        .to_string();

    let mut projection = binding();
    projection.input_fields.clear();
    let cache = super::scan::SourceSchemaCache::default();
    let access = engine.access_for_agent(&projection.agent_did).unwrap();
    let empty = super::scan::fetch_source_doc(
        &node,
        &access,
        &cache,
        "WorkUnit",
        &doc_id,
        None,
        &projection,
    )
    .await
    .unwrap();
    assert_eq!(empty, json!({}), "empty input_fields grants no source data");
    projection.input_fields = vec![
        "work_unit_id".into(),
        "repository_id".into(),
        "base_sha".into(),
        "branch".into(),
    ];
    let narrow = super::scan::fetch_source_doc(
        &node,
        &access,
        &cache,
        "WorkUnit",
        &doc_id,
        None,
        &projection,
    )
    .await
    .unwrap();
    assert!(narrow.get("owned_files").is_none());
    assert!(
        emit_plan_from_source(&callback(), &narrow).is_err(),
        "omitted manifest cannot authorize workspace paths"
    );
    projection.input_fields.push("owned_files".into());
    let admitted = super::scan::fetch_source_doc(
        &node,
        &access,
        &cache,
        "WorkUnit",
        &doc_id,
        None,
        &projection,
    )
    .await
    .unwrap();
    assert!(emit_plan_from_source(&callback(), &admitted).is_ok());

    engine.deliver_arrivals(Some("WorkUnit")).await;

    let query = format!(
        r#"{{
            CallbackInvocation(
                filter: {{ owner_node_did: {{ _eq: "{owner}" }} }},
                limit: 10
            ) {{
                invocation_id
                owner_node_did
                agent_did
                lifecycle_state
                idempotency_key
                input
                origin
            }}
        }}"#,
        owner = gents_store::graphql::escape_graphql_string(&owner_node_did),
    );
    let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let response = access.execute(&query).await.unwrap();
    let rows = response
        .get("data")
        .and_then(|data| data.get("CallbackInvocation"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["owner_node_did"], owner_node_did);
    assert_eq!(rows[0]["agent_did"], fixture_agent_did(FIXTURE_AGENT_NONCE));
    assert_eq!(rows[0]["origin"]["source_doc_id"], doc_id);
    assert_eq!(rows[0]["input"]["work_unit_id"], "unit-scan");
    assert!(rows[0]["input"].get("_docID").is_none());
    engine.deliver_arrivals(Some("WorkUnit")).await;
    let repeated = access.execute(&query).await.unwrap();
    assert_eq!(
        repeated["data"]["CallbackInvocation"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn artifact_bytes_for_id() -> Vec<u8> {
    gents_pack::plugin::test_fixtures::build_plugin_afb(
        &gents_pack::plugin::test_fixtures::constant_output_wat(b"{}"),
    )
}

fn module_doc(wasm: &[u8], args: &serde_json::Value, signer: &str) -> CallbackModuleDoc {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    let module_id = compute_module_id(wasm, args, 1).unwrap();
    CallbackModuleDoc {
        module_id,
        node_did: "did:key:zWriter".into(),
        tags: vec![],
        abi_version: Some(1),
        artifact_bytes: Some(STANDARD.encode(wasm)),
        canonical_args: Some(serde_json::to_string(args).unwrap()),
        signer_did: Some(signer.into()),
        provenance: Some("fixture_create_workspace".into()),
        enabled: true,
        fuel_limit: Some(50_000_000),
        memory_pages: Some(256),
        max_input_bytes: Some(1_000_000),
        max_output_bytes: Some(1_000_000),
    }
}

fn trusted(signer: &str) -> BTreeSet<String> {
    [signer.to_string()].into_iter().collect()
}

fn wat_returns_json(json: &str) -> Vec<u8> {
    gents_pack::plugin::test_fixtures::build_plugin_afb(
        &gents_pack::plugin::test_fixtures::constant_output_wat(json.as_bytes()),
    )
}

fn tight_limits(fuel: u64, pages: u32, max_in: usize, max_out: usize) -> CallbackModuleLimits {
    CallbackModuleLimits {
        fuel_limit: fuel,
        memory_pages: pages,
        max_input_bytes: max_in,
        max_output_bytes: max_out,
    }
}

#[test]
fn module_id_is_stable_across_host_paths_and_arg_key_order() {
    let wasm = artifact_bytes_for_id();
    let root = TempDir::new().unwrap();
    let path_a = root.path().join("one").join("module.wasm");
    let path_b = root.path().join("other-host").join("copy.wasm");
    fs::create_dir_all(path_a.parent().unwrap()).unwrap();
    fs::create_dir_all(path_b.parent().unwrap()).unwrap();
    fs::write(&path_a, &wasm).unwrap();
    fs::write(&path_b, &wasm).unwrap();

    let id_a = compute_module_id(&fs::read(&path_a).unwrap(), &json!({"b": 1, "a": 2}), 1).unwrap();
    let id_b = compute_module_id(&fs::read(&path_b).unwrap(), &json!({"a": 2, "b": 1}), 1).unwrap();
    assert_eq!(id_a, id_b);
    assert!(id_a.starts_with("sha256:"));
    assert_ne!(
        compute_module_id(path_a.to_string_lossy().as_bytes(), &json!({}), 1).unwrap(),
        id_a,
        "module_id must hash decoded bytes, not the host path"
    );
}

#[test]
fn signer_policy_fail_closes_when_missing_or_untrusted() {
    let wasm = artifact_bytes_for_id();
    let mut module = module_doc(&wasm, &json!({}), "did:key:zTrusted");
    let empty = BTreeSet::new();
    let error = validate_callback_module(&module, &empty).unwrap_err();
    assert!(error.contains("no trusted principals"), "{error}");

    module.signer_did = None;
    let error = validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("signer_did is missing"), "{error}");

    module.signer_did = Some("did:key:zTrusted".into());
    module.provenance = None;
    let error = validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("provenance is missing"), "{error}");

    module.provenance = Some("fixture".into());
    module.signer_did = Some("did:key:zStranger".into());
    let error = validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("not a trusted installer"), "{error}");

    module.signer_did = Some("did:key:zTrusted".into());
    validate_callback_module(&module, &trusted("did:key:zTrusted")).expect("trusted signer");
}

#[test]
fn planner_uses_shared_plugin_fuel_memory_and_output_limits() {
    let infinite = gents_pack::plugin::test_fixtures::build_plugin_afb(
        r#"(module (memory (export "memory") 1)
          (func (export "_start") (loop $spin (br $spin))))"#,
    );
    let error = invoke_plugin_planner(&infinite, &tight_limits(100, 1, 1024, 1024), &json!({}))
        .unwrap_err();
    assert!(error.contains("OutOfFuel"), "{error}");
    let memory = gents_pack::plugin::test_fixtures::build_plugin_afb(
        r#"(module (memory (export "memory") 8) (func (export "_start")))"#,
    );
    assert!(
        invoke_plugin_planner(&memory, &tight_limits(10_000, 1, 1024, 1024), &json!({})).is_err()
    );
    let output = wat_returns_json(r#"{"value":"long output"}"#);
    let error = invoke_plugin_planner(
        &output,
        &tight_limits(100_000, 1, 4, 1024),
        &json!({"input":"too long"}),
    )
    .unwrap_err();
    assert!(error.contains("max_input_bytes"), "{error}");
    let error =
        invoke_plugin_planner(&output, &tight_limits(100_000, 1, 1024, 8), &json!({})).unwrap_err();
    assert!(error.contains("BadOutput"), "{error}");
}

#[test]
fn unknown_action_type_denies_the_entire_plan() {
    let wasm = wat_returns_json(r#"{"abi":1,"actions":[{"type":"not_a_real_action"}]}"#);
    let module = module_doc(&wasm, &json!({}), "did:key:zTrusted");
    let caps: BTreeSet<String> = [CAP_CREATE_WORKSPACE, CAP_OBSERVE_DIRTY_BASE]
        .into_iter()
        .map(str::to_string)
        .collect();
    let error = plan_from_module(&module, &json!({}), &caps).unwrap_err();
    assert!(error.contains("unknown ActionPlan action type"), "{error}");
}

#[test]
fn host_path_in_plan_is_denied() {
    let error = parse_action_plan_json(
        r#"{"abi":1,"actions":[{"type":"create_workspace","path_capability":{"mode":"exactPaths","paths":[]},"workspace_id":"ws","work_unit_id":"u","repository_id":"r","base_sha":"s","branch":"/tmp/evil"}]}"#,
    )
    .unwrap_err();
    assert!(error.contains("host path"), "{error}");
    for branch in [
        r"C:\Users\evil",
        r"\\?\C:\foo",
        "file:///tmp/foo",
        "~/secret",
        "topic/../escape",
        r"topic\..\escape",
        "C:foo",
    ] {
        let raw = serde_json::to_string(&json!({
            "abi": 1,
            "actions": [{
                "type": "create_workspace",
                "path_capability": {"mode": "exactPaths", "paths": []},
                "workspace_id": "ws",
                "work_unit_id": "u",
                "repository_id": "r",
                "base_sha": "s",
                "branch": branch,
            }]
        }))
        .unwrap();
        let error = parse_action_plan_json(&raw).unwrap_err();
        assert!(error.contains("host path"), "{branch}: {error}");
    }
}

#[test]
fn extra_action_fields_deny_the_plan() {
    let error = parse_action_plan_json(
        r#"{"abi":1,"actions":[{"type":"create_workspace","path_capability":{"mode":"exactPaths","paths":[]},"workspace_id":"ws","work_unit_id":"u","repository_id":"r","base_sha":"s","branch":"topic","path":"relative"}]}"#,
    )
    .unwrap_err();
    assert!(
        error.contains("schema rejected")
            || error.contains("unknown field")
            || error.contains("host_path"),
        "{error}"
    );
    let error = parse_action_plan_json(
        r#"{"abi":1,"actions":[{"type":"create_workspace","path_capability":{"mode":"exactPaths","paths":[]},"workspace_id":"ws","work_unit_id":"u","repository_id":"r","base_sha":"s","branch":"topic","host_path":"/tmp/ws"}]}"#,
    )
    .unwrap_err();
    assert!(error.contains("host_path"), "{error}");
}

#[test]
fn callback_requires_bounded_afterburner_artifact() {
    let artifact = artifact_bytes_for_id();
    let mut module = module_doc(&artifact, &json!({}), "did:key:zTrusted");
    module.fuel_limit = Some(i64::MAX);
    let error = validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("host maximum"), "{error}");
    let malformed = module_doc(b"not an artifact", &json!({}), "did:key:zTrusted");
    let error = validate_callback_module(&malformed, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("Afterburner"), "{error}");
    let oversized = module_doc(
        &vec![0; MAX_ARTIFACT_BYTES + 1],
        &json!({}),
        "did:key:zTrusted",
    );
    let error = validate_callback_module(&oversized, &trusted("did:key:zTrusted")).unwrap_err();
    assert!(error.contains("max_artifact_bytes"), "{error}");
}

#[test]
fn capability_miss_denies_create_workspace_plan() {
    let Some(wasm) = fixture_create_workspace_artifact() else {
        return;
    };
    let source = json!({
        "owned_files": [],
        "work_unit_id": "unit-1",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic",
        "workspace_id": "ws-1"
    });
    let module = module_doc(wasm, &json!({}), "did:key:zTrusted");
    validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap();
    let caps: BTreeSet<String> = [CAP_CREATE_WORKSPACE, CAP_OBSERVE_DIRTY_BASE]
        .into_iter()
        .map(str::to_string)
        .collect();
    let plan = plan_from_module(&module, &source, &caps).expect("plan");
    let missing = BTreeSet::from([CAP_OBSERVE_DIRTY_BASE.to_string()]);
    let error = plan.validate_against(&missing).unwrap_err().to_string();
    assert!(
        error.contains("missing capability create_workspace"),
        "{error}"
    );
}

#[test]
fn fixture_artifact_emits_valid_create_workspace_plan() {
    let Some(wasm) = fixture_create_workspace_artifact() else {
        return;
    };
    let source = json!({
        "owned_files": [],
        "work_unit_id": "unit-1",
        "repository_id": "repo-1",
        "base_sha": "abc",
        "branch": "topic",
        "workspace_id": "ws-1",
        "api_token": "should-be-stripped"
    });
    let module = module_doc(
        wasm,
        &json!({"adapter": "git_worktree"}),
        "did:key:zTrusted",
    );
    validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap();
    let caps: BTreeSet<String> = [CAP_CREATE_WORKSPACE, CAP_OBSERVE_DIRTY_BASE]
        .into_iter()
        .map(str::to_string)
        .collect();
    let stripped = strip_secret_fields(source);
    let plan = plan_from_module(&module, &stripped, &caps).expect("fixture plan");
    let canonical = action_plan_canonical_json(&plan).expect("canonical");
    assert!(!canonical.contains("host_path"), "{canonical}");
    assert!(!canonical.contains("/tmp"), "{canonical}");
    assert!(!canonical.contains("api_token"), "{canonical}");
    assert_eq!(canonical, action_plan_canonical_json(&plan).unwrap());
    assert!(canonical.contains("\"abi\":1"));
    assert!(canonical.contains("\"adapter\":\"git_worktree\""));
    match &plan.actions[0] {
        HostAction::CreateWorkspace(action) => {
            assert_eq!(action.workspace_id, "ws-1");
            assert_eq!(action.work_unit_id, "unit-1");
            assert_eq!(action.adapter.as_str(), "git_worktree");
        }
        HostAction::FreezeWorkspaceBase(_)
        | HostAction::SealWorkspace(_)
        | HostAction::IntegrateWorkspace(_)
        | HostAction::CleanupWorkspace(_) => panic!("expected create_workspace"),
    }
    plan.validate_against(&caps).expect("capabilities");

    let mut module_binding = callback();
    module_binding.handler = gents_documents::CallbackHandler::Module {
        module_id: module.module_id.clone(),
        workspace_agents: Some(test_workspace_agents()),
    };
    module_binding.capabilities = vec![CAP_CREATE_WORKSPACE.into(), CAP_OBSERVE_DIRTY_BASE.into()];
    let via_binding = plan_from_callback(&module_binding, &stripped, Some(&module)).expect("wired");
    let mut expected = plan.clone();
    if let HostAction::CreateWorkspace(action) = &mut expected.actions[0] {
        let agents = test_workspace_agents();
        action.writer_agent_did = Some(agents.writer_agent_did);
        action.integrator_agent_did = Some(agents.integrator_agent_did);
    }
    assert_eq!(via_binding, expected);

    let clone_caps: BTreeSet<String> = [
        CAP_CREATE_WORKSPACE,
        CAP_OBSERVE_DIRTY_BASE,
        CAP_CLONE_ARTIFACTS,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let builtin_binding = callback();
    let builtin = emit_plan_from_source(&builtin_binding, &stripped).expect("builtin");
    builtin.validate_against(&clone_caps).expect("builtin caps");
}

#[test]
fn canonical_action_plan_sorts_object_keys() {
    let plan = emit_plan_from_source(
        &callback(),
        &json!({
            "owned_files": [],
            "work_unit_id": "unit-1",
            "repository_id": "repo-1",
            "base_sha": "abc",
            "branch": "topic",
            "workspace_id": "ws-1"
        }),
    )
    .unwrap();
    let canonical = action_plan_canonical_json(&plan).unwrap();
    let abi = canonical.find("\"abi\"").unwrap();
    let actions = canonical.find("\"actions\"").unwrap();
    assert!(abi < actions, "{canonical}");
    let parsed = parse_action_plan_json(&canonical).unwrap();
    assert_eq!(parsed, plan);
}

/// Absent optional fields render as GraphQL `null`, never `""`: the empty
/// string is a real value, so a later query must be able to tell the two apart.
#[test]
fn create_callback_result_mutation_renders_absent_fields_as_null_not_empty_string() {
    let result = CallbackResultDoc {
        created_at: Some("2024-01-01T00:00:00Z".to_owned()),
        ..sample_result("res-1", "inv-1", "did:key:zWriter")
    };
    let mutation = create_callback_result_mutation(&result, "agent-doc");
    assert!(mutation.contains("binding_id: null,"), "{mutation}");
    assert!(mutation.contains("workspace_id: null,"), "{mutation}");
    assert!(mutation.contains("work_unit_id: null,"), "{mutation}");
    assert!(
        mutation.contains("caused_by_correlation: null,"),
        "{mutation}"
    );
    assert!(!mutation.contains(r#""""#), "{mutation}");

    let present = CallbackResultDoc {
        binding_id: Some("bind-1".to_owned()),
        workspace_id: Some("ws-1".to_owned()),
        work_unit_id: Some("unit-1".to_owned()),
        caused_by_correlation: Some("corr-1".to_owned()),
        ..result
    };
    let mutation = create_callback_result_mutation(&present, "agent-doc");
    assert!(mutation.contains(r#"binding_id: "bind-1","#), "{mutation}");
    assert!(mutation.contains(r#"workspace_id: "ws-1","#), "{mutation}");
    assert!(
        mutation.contains(r#"work_unit_id: "unit-1","#),
        "{mutation}"
    );
    assert!(
        mutation.contains(r#"caused_by_correlation: "corr-1","#),
        "{mutation}"
    );
}

#[test]
fn update_invocation_mutation_renders_absent_fields_as_null_not_empty_string() {
    let invocation = CallbackInvocationDoc {
        idempotency_key: "key-1".into(),
        attempts: Some(1),
        ..sample_invocation("inv-1", "did:key:zWriter", "doc-1")
    };
    let mutation = update_invocation_mutation("bae-inv-1", &invocation);
    assert!(mutation.contains("action_plan: null,"), "{mutation}");
    assert!(mutation.contains("error: null,"), "{mutation}");
    assert!(mutation.contains("claimed_at: null,"), "{mutation}");
    assert!(!mutation.contains(r#""""#), "{mutation}");

    let failed = CallbackInvocationDoc {
        lifecycle_state: LIFECYCLE_FAILED.into(),
        attempts: Some(2),
        action_plan: Some("[]".into()),
        action_journal: Some("[]".into()),
        error: Some("boom".into()),
        claimed_at: Some("2024-01-01T00:00:00Z".into()),
        ..invocation
    };
    let mutation = update_invocation_mutation("bae-inv-1", &failed);
    assert!(mutation.contains(r#"action_plan: "[]","#), "{mutation}");
    assert!(mutation.contains(r#"error: "boom","#), "{mutation}");
    assert!(
        mutation.contains(r#"claimed_at: "2024-01-01T00:00:00Z","#),
        "{mutation}"
    );
}

/// Workspace packs select one binding's results with
/// `{ binding_id: { _eq: ... } }`, so the stored result must carry it;
/// results are agent-owned with user read via parent link, and never fall back
/// when the agent key is unavailable.
#[nuclei::test]
async fn callback_result_selection_ownership_and_missing_key_scenarios() {
    use gents_store::identity::{KeyIdentity, NodeIdentity};
    use identity::Identity as _;

    let home = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None).unwrap();
    let outsider = KeyIdentity::load_or_create(home.path().join("outsider.key"), None).unwrap();
    let db = test_node("callback-results").await;
    let node = db.node.clone();
    let owner_node_did = db.node_identity.did().to_owned();
    super::seed_test_agent(&node, &owner_node_did).await;
    super::grant_test_node_administrator(&node, user.did()).await;
    super::grant_test_node_read(&node, outsider.did()).await;
    let user_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(user.did()).unwrap(),
    );
    let outsider_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(outsider.did()).unwrap(),
    );
    let agent_access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);

    // callback_result_never_falls_back_when_agent_key_is_unavailable
    let keypair = crypto::ed25519_key_from_seed(&[93_u8; 32][..]).unwrap();
    let unavailable =
        identity::RawIdentity::from_bytes(crypto::KeyType::Ed25519, keypair.as_slice()).unwrap();
    let missing_key_result = CallbackResultDoc {
        agent_did: unavailable.did().unwrap().to_string(),
        ..sample_result(
            "unavailable-agent-result",
            "unavailable-agent-invocation",
            "did:key:runtime",
        )
    };
    let missing_key_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(&missing_key_result.agent_did).unwrap(),
    );
    assert!(super::documents::create_callback_result(
        &node,
        &missing_key_access,
        &missing_key_result
    )
    .await
    .is_err());
    let response = node.execute("{ CallbackResult { result_id } }").await;
    assert!(
        gents_store::graphql::rows::<serde_json::Value>(&response, "CallbackResult")
            .unwrap()
            .is_empty()
    );

    // callback_result_is_agent_owned_and_parent_link_grants_user_read
    let owned = sample_result("owned-result", "owned-invocation", &owner_node_did);
    super::documents::create_callback_result(&node, &agent_access, &owned)
        .await
        .unwrap();
    let query = "{ CallbackResult { _docID result_id } }";
    for access in [&user_access, &agent_access] {
        assert_eq!(
            access.execute(query).await.unwrap()["data"]["CallbackResult"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    assert!(
        outsider_access.execute(query).await.unwrap()["data"]["CallbackResult"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let agents = user_access.execute("{ Agent { _docID } }").await.unwrap();
    let agent_doc = agents["data"]["Agent"][0]["_docID"].as_str().unwrap();
    assert!(!agent_doc.is_empty());

    // callback_results_are_selectable_by_their_binding
    for (invocation_id, binding_id) in [
        ("inv-a", "maintenance-execute-workspace"),
        ("inv-b", "other"),
    ] {
        let doc = CallbackResultDoc {
            binding_id: Some(binding_id.to_owned()),
            ..sample_result(
                &format!("res-{invocation_id}"),
                invocation_id,
                &owner_node_did,
            )
        };
        let stored = super::documents::create_callback_result(&node, &agent_access, &doc)
            .await
            .expect("result stored");
        assert_eq!(stored.binding_id.as_deref(), Some(binding_id));
    }
    let response = agent_access
        .execute(
            r#"{ CallbackResult(filter: { binding_id: { _eq: "maintenance-execute-workspace" } }) { invocation_id } }"#,
        )
        .await
        .unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_value(response["data"]["CallbackResult"].clone()).expect("rows");
    assert_eq!(rows, vec![json!({"invocation_id": "inv-a"})]);
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn every_invocation_origin_names_its_binding() {
    use gents_documents::CallbackInvocationOrigin;
    let event = CallbackInvocationOrigin::Event {
        binding_id: "one".to_owned(),
        source_collection: "WorkUnit".to_owned(),
        source_doc_id: "doc".to_owned(),
        source_version: None,
    };
    let group = CallbackInvocationOrigin::EventGroup {
        binding_id: "two".to_owned(),
        group_key: "key".to_owned(),
    };
    assert_eq!(event.binding_id(), "one");
    assert_eq!(group.binding_id(), "two");
}

struct Backlog {
    _db: gents_store::test_support::TestStore,
    node: Arc<defra_node::Node>,
    owner: String,
    access: gents_store::config_client::ConfigAccess,
    history: String,
}

impl Backlog {
    async fn load_config(
        &self,
    ) -> (
        CallbackBindingDoc,
        gents_documents::EventSource,
        gents_documents::Callback,
        super::documents::CallbackConfigDocIds,
        String,
    ) {
        let binding = super::documents::load_binding(&self.node, "bind-backlog", &self.owner)
            .await
            .unwrap()
            .unwrap();
        let source =
            super::documents::load_event_source(&self.node, &binding.event_source_id, &self.owner)
                .await
                .unwrap()
                .unwrap();
        let callback =
            super::documents::load_callback(&self.node, &binding.callback_id, &self.owner)
                .await
                .unwrap()
                .unwrap();
        let ids = self.config_ids().await;
        let generation =
            super::documents::configuration_generation(&binding, &source, &callback, &ids).unwrap();
        (binding, source, callback, ids, generation)
    }

    fn backlog_invocation(
        &self,
        invocation_id: String,
        source_doc_id: String,
        generation: Option<String>,
        action_journal: Option<String>,
    ) -> CallbackInvocationDoc {
        CallbackInvocationDoc {
            callback_id: "cb-backlog".into(),
            configuration_generation: generation,
            origin: gents_documents::CallbackInvocationOrigin::Event {
                binding_id: "bind-backlog".into(),
                source_collection: "BacklogWork".into(),
                source_doc_id: source_doc_id.clone(),
                source_version: None,
            },
            idempotency_key: invocation_id.clone(),
            action_journal,
            ..sample_invocation(&invocation_id, &self.owner, &source_doc_id)
        }
    }

    async fn config_ids(&self) -> super::documents::CallbackConfigDocIds {
        let rows = self
            .access
            .execute("{CallbackBinding {_docID} EventSource {_docID} Callback {_docID}}")
            .await
            .unwrap();
        super::documents::CallbackConfigDocIds {
            binding: rows["data"]["CallbackBinding"][0]["_docID"]
                .as_str()
                .unwrap()
                .into(),
            source: rows["data"]["EventSource"][0]["_docID"]
                .as_str()
                .unwrap()
                .into(),
            callback: rows["data"]["Callback"][0]["_docID"]
                .as_str()
                .unwrap()
                .into(),
        }
    }
    async fn registered() -> Self {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        use gents_store::collection::Collection;
        use gents_store::config_client::ConfigAccess;
        let db = test_node("backlog").await;
        let node = db.node.clone();
        let owner = db.node_identity.did().to_owned();
        super::seed_test_agent(&node, &owner).await;
        let access = ConfigAccess::local_as(node.clone(), identity::Did::new(&owner).unwrap());
        access
            .add_collection("type BacklogWork { label: String }")
            .await
            .unwrap();
        let mut backlog = Self {
            _db: db,
            node,
            owner,
            access,
            history: String::new(),
        };
        backlog.history = backlog.create("history").await;
        let documents = [
            (
                Collection::Callback,
                json!({"callback_id":"cb-backlog","handler":{"kind":"built_in","emitter":"create_workspace"},
                    "capabilities":["create_workspace"],"enabled":true}),
            ),
            (
                Collection::EventSource,
                json!({"event_source_id":"backlog","source_collection":"BacklogWork","event_kind":"created"}),
            ),
            (
                Collection::CallbackBinding,
                json!({"binding_id":"bind-backlog","agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),"event_source_id":"backlog","callback_id":"cb-backlog",
                    "input_fields":["label"],"enabled":true}),
            ),
        ]
        .into_iter()
        .map(|(collection, mut value)| {
            value["node_did"] = json!(backlog.owner);
            DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            }
        })
        .collect();
        let plan = DesiredStateApplyPlan::new(documents).unwrap();
        backlog
            .access
            .transact_write("test.backlog_config", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
        backlog
    }

    async fn add_binding(&self, binding_id: &str) {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        let value = json!({"binding_id":binding_id,"agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),"event_source_id":"backlog","callback_id":"cb-backlog",
            "input_fields":["label"],"enabled":true,"node_did":self.owner});
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::CallbackBinding,
            add: value.clone(),
            update: value,
        }])
        .unwrap();
        self.access
            .transact_write("test.backlog_binding", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    async fn create(&self, label: &str) -> String {
        let response = self
            .access
            .write(
                "test.backlog_work",
                &format!(
                    "mutation {{ create_BacklogWork(input: {{label: \"{label}\"}}) {{ _docID }} }}"
                ),
            )
            .await
            .unwrap();
        gents_store::graphql::created_doc_id(&response, "BacklogWork").unwrap()
    }

    fn engine(&self) -> super::CallbackEngine {
        let mut engine = super::CallbackEngine::new(
            self.node.clone(),
            self.owner.clone(),
            None,
            nuclei::sync::CancellationToken::new(),
        );
        engine.snapshots = Some(super::test_snapshot());
        engine.plugins = Arc::new(gents_plugin_exec::executor::PluginExecutor::new(None));
        engine
    }

    async fn start_engine(&self) {
        let mut engine = self.engine();
        engine.reconcile_bindings().await;
        engine.deliver_arrivals(None).await;
    }

    async fn invoked(&self) -> Vec<String> {
        let response = fixture_agent_access(&self.node, FIXTURE_AGENT_NONCE)
            .execute("{ CallbackInvocation { origin } }")
            .await
            .unwrap();
        let mut docs = response["data"]["CallbackInvocation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["origin"]["source_doc_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        docs.sort();
        docs
    }

    async fn cursor(&self) -> String {
        let owner = self.owner.as_str();
        self.access
            .transact_write("test.backlog_cursor", |txn| {
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        gents_documents::event_consumer::load_or_seed(
                            txn,
                            owner,
                            &gents_protocol::event_delivery::EventConsumer::CallbackBinding {
                                binding_id: "bind-backlog".into(),
                            },
                        )
                        .await?
                        .cursor
                        .after,
                    )
                })
            })
            .await
            .unwrap()
    }
}

#[nuclei::test]
async fn callback_claim_uses_modeled_selected_agent_grants() {
    let backlog = Backlog::registered().await;
    let access = fixture_agent_access(&backlog.node, FIXTURE_AGENT_NONCE);
    let (_, _, callback, _, generation) = backlog.load_config().await;
    let binding_row = backlog
        .access
        .execute("{ CallbackBinding { _docID } }")
        .await
        .unwrap();
    let binding_doc = binding_row["data"]["CallbackBinding"][0]["_docID"]
        .as_str()
        .unwrap();
    for (index, case) in gents_lean_vocab::families::household_callback_binding_claim::cases()
        .into_iter()
        .enumerate()
    {
        if case.input.revoked {
            backlog
                .access
                .delete_actor_relationship(
                    "CallbackBinding",
                    binding_doc,
                    "reader",
                    &identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap(),
                )
                .await
                .unwrap();
        }
        let invocation = backlog.backlog_invocation(
            format!("modeled-{index}"),
            format!("source-{index}"),
            Some(generation.clone()),
            Some("[]".into()),
        );
        let invocation =
            super::documents::create_pending_invocation(&backlog.node, &access, &invocation)
                .await
                .unwrap();
        let claim = super::claim::claim_invocation(
            &backlog.node,
            &access,
            &backlog.owner,
            &invocation,
            &callback,
            None,
            None,
        )
        .await;
        case.check(claim.is_ok_and(|value| value.is_some()));
    }
    backlog.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn callback_claim_checks_enabled_and_invoke_only_before_admission() {
    let backlog = Backlog::registered().await;
    let access = fixture_agent_access(&backlog.node, FIXTURE_AGENT_NONCE);
    let (_, _, callback, _, generation) = backlog.load_config().await;
    let agent_rows = backlog.access.execute("{Agent {_docID}}").await.unwrap();
    let agent_doc = agent_rows["data"]["Agent"][0]["_docID"].as_str().unwrap();
    let agent_did = identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap();
    let set_enabled = |enabled: bool| {
        let access = &backlog.access;
        async move {
            access
                .write(
                    "test.callback.agent_enabled",
                    &format!(
                        "mutation {{update_Agent(docID:\"{}\",input:{{enabled:{enabled}}}){{_docID}}}}",
                        gents_store::graphql::escape_graphql_string(agent_doc)
                    ),
                )
                .await
                .unwrap();
        }
    };
    let mut executor = true;
    let mut reader = false;
    let mut claimed = None;
    for case in gents_lean_vocab::families::household_unattended_callback_claim::cases() {
        let name = &case.input.name;
        let pending = CallbackInvocationDoc {
            agent_did: if case.input.actor_matches {
                fixture_agent_did(FIXTURE_AGENT_NONCE)
            } else {
                "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH".into()
            },
            ..backlog.backlog_invocation(
                format!("invoke-check-{name}"),
                format!("source-{name}"),
                Some(generation.clone()),
                None,
            )
        };
        let pending = super::documents::create_pending_invocation(&backlog.node, &access, &pending)
            .await
            .unwrap();
        set_enabled(case.input.enabled).await;
        let invoke = case.input.invoke == "allowed";
        if !invoke && !reader {
            backlog
                .access
                .add_actor_relationship("Agent", agent_doc, "reader", &agent_did)
                .await
                .unwrap();
            reader = true;
        }
        if invoke != executor {
            if invoke {
                backlog
                    .access
                    .add_actor_relationship("Agent", agent_doc, "executor", &agent_did)
                    .await
                    .unwrap();
            } else {
                backlog
                    .access
                    .delete_actor_relationship("Agent", agent_doc, "executor", &agent_did)
                    .await
                    .unwrap();
            }
            executor = invoke;
        }
        let claim = super::claim::claim_invocation(
            &backlog.node,
            &access,
            &backlog.owner,
            &pending,
            &callback,
            None,
            None,
        )
        .await;
        let admitted = claim.as_ref().is_ok_and(|row| row.is_some());
        if admitted {
            claimed = claim.unwrap();
        }
        case.check(admitted);
    }
    let claimed = claimed.unwrap();
    if executor {
        backlog
            .access
            .delete_actor_relationship("Agent", agent_doc, "executor", &agent_did)
            .await
            .unwrap();
    }
    set_enabled(false).await;
    let recovered = super::claim::claim_invocation(
        &backlog.node,
        &access,
        &backlog.owner,
        &claimed,
        &callback,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(recovered.is_some());
    backlog.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn callback_repository_placement_reads_with_selected_agent() -> anyhow::Result<()> {
    use gents_store::identity::NodeIdentity;
    let db = test_node("callback-placement").await;
    let node = db.node.clone();
    let root = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    let binding = gents_store::identity::provision_agent_identity(&root)?;
    let other_binding = gents_store::identity::provision_agent_identity(&root)?;
    let agent = gents_store::identity::resolve_agent_identity(&root, &binding)?;
    let other = gents_store::identity::resolve_agent_identity(&root, &other_binding)?;
    let owner = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(root.did())?,
    );
    for executor in [agent.did(), other.did()] {
        gents_store::identity::GrantSet::AgentBaseline
            .grant(&owner, &identity::Did::new(executor)?)
            .await?;
    }
    let selected = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent.as_ref(),
    )?;
    let sibling = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(other.did())?,
        other.as_ref(),
    )?;
    let response = owner.write("test.callback.placement", &format!(
        "mutation {{create_RepositoryPlacement(input:{{node_did:\"{}\",repository_id:\"repo\",host_path:\"/tmp/repo\",enabled:true}}){{_docID}}}}",
        gents_store::graphql::escape_graphql_string(root.did()))).await?;
    let doc = gents_store::graphql::created_doc_id(&response, "RepositoryPlacement")?;
    owner
        .add_actor_relationship(
            "RepositoryPlacement",
            &doc,
            "reader",
            &identity::Did::new(agent.did())?,
        )
        .await?;
    for case in gents_lean_vocab::families::household_callback_placement::cases() {
        if case.input.revoked {
            owner
                .delete_actor_relationship(
                    "RepositoryPlacement",
                    &doc,
                    "reader",
                    &identity::Did::new(agent.did())?,
                )
                .await?;
        }
        let visible = if case.input.role == "user" {
            assert!(super::documents::load_repository_placement(
                &owner,
                "repo",
                root.did(),
                agent.did(),
            )
            .await
            .is_err());
            let owner_did = root.did();
            owner
                .transact_readonly("test.callback.owner_placement", |txn| {
                    Box::pin(async move {
                        gents_documents::read_desired_state_document_in_txn(
                            txn,
                            gents_store::collection::Collection::RepositoryPlacement,
                            owner_did,
                            "repo",
                        )
                        .await
                    })
                })
                .await?
                .is_some()
        } else if case.input.role == "agent" {
            super::documents::load_repository_placement(&selected, "repo", root.did(), agent.did())
                .await?
                .is_some()
        } else {
            super::documents::load_repository_placement(&sibling, "repo", root.did(), other.did())
                .await?
                .is_some()
        };
        case.check(visible);
    }
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn callback_children_publish_atomically_and_duplicate_writes_nothing() -> anyhow::Result<()> {
    use gents_store::identity::NodeIdentity;
    let visible = |response: &serde_json::Value, collection: &str| {
        !response["data"][collection].as_array().unwrap().is_empty()
    };
    let directory = tempfile::tempdir()?;
    let user = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("user.key"),
        None,
    )?;
    let db = test_node("callback-parent").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    super::grant_test_node_administrator(&node, user.did()).await;
    let agent = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let reader = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(user.did())?,
    );
    let agent_did = fixture_agent_did(FIXTURE_AGENT_NONCE);
    let invocation = CallbackInvocationDoc {
        agent_did: agent_did.clone(),
        callback_id: "callback".into(),
        origin: gents_documents::CallbackInvocationOrigin::Event {
            binding_id: "binding".into(),
            source_collection: "Work".into(),
            source_doc_id: "doc".into(),
            source_version: None,
        },
        idempotency_key: "atomic-pending".into(),
        ..sample_invocation("atomic-pending", owner, "doc")
    };
    super::documents::create_pending_invocation(&node, &agent, &invocation).await?;
    let pending_query =
        "{CallbackInvocation(filter:{invocation_id:{_eq:\"atomic-pending\"}}){_docID}}";
    let pending = agent.execute(pending_query).await?;
    let committed_pending_user =
        visible(&reader.execute(pending_query).await?, "CallbackInvocation");
    super::documents::create_pending_invocation(&node, &agent, &invocation).await?;
    assert_eq!(agent.execute(pending_query).await?, pending);
    let duplicate_pending_user =
        visible(&reader.execute(pending_query).await?, "CallbackInvocation");
    let result = CallbackResultDoc {
        agent_did: agent_did.clone(),
        ..sample_result("atomic-result", "atomic-invocation", owner)
    };
    super::documents::create_callback_result(&node, &agent, &result).await?;
    let query = "{CallbackResult(filter:{invocation_id:{_eq:\"atomic-invocation\"}}){_docID}}";
    let rows = agent.execute(query).await?;
    let committed_agent = visible(&rows, "CallbackResult");
    let committed_user = visible(&reader.execute(query).await?, "CallbackResult");
    assert_eq!(committed_pending_user, committed_user);
    super::documents::create_callback_result(&node, &agent, &result).await?;
    assert_eq!(agent.execute(query).await?, rows);
    let duplicate_user = visible(&reader.execute(query).await?, "CallbackResult");
    assert_eq!(duplicate_pending_user, duplicate_user);
    let duplicate_agent = visible(&agent.execute(query).await?, "CallbackResult");

    let mut aborted = result.clone();
    aborted.result_id = "aborted-result".into();
    aborted.invocation_id = "aborted-invocation".into();
    let rolled_back: anyhow::Result<()> = agent
        .transact_write("test.callback.atomic_abort", |txn| {
            let aborted = &aborted;
            Box::pin(async move {
                super::documents::create_callback_result_in_txn(txn, aborted).await?;
                anyhow::bail!("abort after child and parent are staged")
            })
        })
        .await;
    assert!(rolled_back.is_err());
    let query = "{CallbackResult(filter:{invocation_id:{_eq:\"aborted-invocation\"}}){_docID}}";
    let aborted_agent = visible(&agent.execute(query).await?, "CallbackResult");
    let aborted_user = visible(&reader.execute(query).await?, "CallbackResult");
    for case in gents_lean_vocab::families::household_callback_child::cases() {
        let (user_read, agent_read) = match case.input.name.as_str() {
            "commit" => (committed_user, committed_agent),
            "duplicate" => (duplicate_user, duplicate_agent),
            "abort" => (aborted_user, aborted_agent),
            name => panic!("callback child scenario has no {name} step"),
        };
        case.check(
            gents_lean_vocab::families::household_callback_child::ChildRead {
                user_read,
                agent_read,
            },
        );
    }
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn callback_claim_rechecks_modeled_source_visibility_and_generation() {
    let backlog = Backlog::registered().await;
    let access = fixture_agent_access(&backlog.node, FIXTURE_AGENT_NONCE);
    let (binding, source, callback, ids, _) = backlog.load_config().await;
    let source_rows = backlog
        .access
        .execute("{ EventSource { _docID } }")
        .await
        .unwrap();
    let source_doc = source_rows["data"]["EventSource"][0]["_docID"]
        .as_str()
        .unwrap();
    let agent_did = identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap();
    for case in gents_lean_vocab::families::household_callback_generation_claim::cases() {
        let name = case.input.name.as_str();
        if !case.input.source_visible {
            backlog
                .access
                .delete_actor_relationship("EventSource", source_doc, "reader", &agent_did)
                .await
                .unwrap();
        }
        let mut observed_binding = binding.clone();
        let mut observed_source = source.clone();
        let mut observed_callback = callback.clone();
        let mut observed_ids = ids.clone();
        match name {
            "source_filter" => observed_source.filter = Some("{ label: { _eq: \"old\" } }".into()),
            "binding_input" => observed_binding.input_fields.push("former".into()),
            "callback_handler" => {
                observed_callback.handler = gents_documents::CallbackHandler::Module {
                    module_id: "former".into(),
                    workspace_agents: None,
                }
            }
            "binding_recreated" => observed_ids.binding = "former-binding".into(),
            "source_recreated" => observed_ids.source = "former-source".into(),
            "callback_recreated" => observed_ids.callback = "former-callback".into(),
            _ => {}
        }
        let generation = case.input.observed.is_some().then(|| {
            super::documents::configuration_generation(
                &observed_binding,
                &observed_source,
                &observed_callback,
                &observed_ids,
            )
            .unwrap()
        });
        let invocation = backlog.backlog_invocation(
            format!("generation-{name}"),
            format!("generation-{name}"),
            generation,
            Some("[]".into()),
        );
        let pending =
            super::documents::create_pending_invocation(&backlog.node, &access, &invocation)
                .await
                .unwrap();
        let actual = super::claim::claim_invocation(
            &backlog.node,
            &access,
            &backlog.owner,
            &pending,
            &callback,
            None,
            None,
        )
        .await
        .is_ok_and(|claim| claim.is_some());
        if !case.input.source_visible {
            backlog
                .access
                .add_actor_relationship("EventSource", source_doc, "reader", &agent_did)
                .await
                .unwrap();
        }
        case.check(actual);
    }
    backlog.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn callback_module_plan_commits_only_with_modeled_native_authority() {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    let backlog = Backlog::registered().await;
    let access = fixture_agent_access(&backlog.node, FIXTURE_AGENT_NONCE);
    let make = |collection, value: serde_json::Value| DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    };
    let plan = DesiredStateApplyPlan::new(vec![
        make(
            gents_store::collection::Collection::CallbackModule,
            json!({"node_did":backlog.owner,"module_id":"module"}),
        ),
        make(
            gents_store::collection::Collection::Callback,
            json!({"node_did":backlog.owner,"callback_id":"cb-backlog", "display_name":"admitted",
            "handler":{"kind":"module","module_id":"module"}}),
        ),
    ])
    .unwrap();
    backlog
        .access
        .transact_write("test.callback.module_config", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    let (_, _, callback, _, generation) = backlog.load_config().await;
    let module = super::documents::load_callback_module(&backlog.node, "module", &backlog.owner)
        .await
        .unwrap()
        .unwrap();
    let module_row = backlog
        .access
        .execute("{CallbackModule {_docID}}")
        .await
        .unwrap();
    let module_doc = module_row["data"]["CallbackModule"][0]["_docID"]
        .as_str()
        .unwrap();
    let agent_did = identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap();
    let mut admitted = None;
    for case in gents_lean_vocab::families::household_callback_module_claim::cases() {
        let name = case.input.name.as_str();
        if !case.input.visible {
            backlog
                .access
                .delete_actor_relationship("CallbackModule", module_doc, "reader", &agent_did)
                .await
                .unwrap();
        }
        let invocation = backlog.backlog_invocation(
            format!("module-{name}"),
            format!("module-{name}"),
            Some(generation.clone()),
            Some("[]".into()),
        );
        let pending =
            super::documents::create_pending_invocation(&backlog.node, &access, &invocation)
                .await
                .unwrap();
        let mut prepared = module.clone();
        if name == "changed" {
            prepared.provenance = Some("changed".into());
        }
        let candidate_plan = case.input.prepared.then_some("[]");
        let claiming = super::claim::claim_invocation(
            &backlog.node,
            &access,
            &backlog.owner,
            &pending,
            &callback,
            Some((
                if name == "recreated" {
                    "former-module"
                } else {
                    module_doc
                },
                &prepared,
            )),
            candidate_plan,
        );
        let claim = if case.input.committed {
            claiming.await
        } else {
            let mut competing = pending.clone();
            let deny = async {
                super::run::deny(
                    &backlog.node,
                    &access,
                    &mut competing,
                    "a competing planner denied it",
                )
                .await
                .expect("the competing denial commits while the claim waits");
            };
            let (claim, paused) =
                gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
                    claiming, deny,
                )
                .await;
            assert!(paused, "the claim paused after staging its plan");
            let stored = super::documents::load_invocation(
                &backlog.node,
                &pending.invocation_id,
                &pending.owner_node_did,
                &pending.agent_did,
            )
            .await
            .unwrap()
            .expect("the invocation row survives");
            assert_eq!(stored.action_plan, None, "{name}: no plan persisted");
            claim
        };
        if !case.input.visible {
            backlog
                .access
                .add_actor_relationship("CallbackModule", module_doc, "reader", &agent_did)
                .await
                .unwrap();
        }
        let claimed = claim.as_ref().is_ok_and(|value| value.is_some());
        if claimed {
            admitted = claim.unwrap();
        }
        case.check(claimed);
    }
    let admitted = admitted.unwrap();
    assert_eq!(admitted.action_plan.as_deref(), Some("[]"));
    let recovered = super::claim::claim_invocation(
        &backlog.node,
        &access,
        &backlog.owner,
        &admitted,
        &callback,
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(recovered.action_plan, admitted.action_plan);
    let mut changed = callback.clone();
    changed.display_name = Some("changed".into());
    let plan = DesiredStateApplyPlan::new(vec![make(
        gents_store::collection::Collection::Callback,
        serde_json::to_value(&changed).unwrap(),
    )])
    .unwrap();
    backlog
        .access
        .transact_write("test.callback.changed_config", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    for case in gents_lean_vocab::families::household_callback_recovery_configuration::cases() {
        let mut row = admitted.clone();
        if !case.input.claimed {
            row.lifecycle_state = LIFECYCLE_PENDING.into();
        }
        let selected = super::run::callback_for_recovery(&backlog.node, &row)
            .await
            .unwrap()
            .unwrap();
        case.check(selected.display_name.unwrap_or_default());
    }
    backlog.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn callback_cursor_waits_for_a_successful_claim() {
    async fn checkpoint(
        access: &gents_store::config_client::ConfigAccess,
        owner: &str,
        through: &str,
    ) -> bool {
        access
            .transact_write("test.callback_claim_checkpoint", |txn| {
                Box::pin(async move {
                    gents_documents::event_consumer::checkpoint_prefix(
                        txn,
                        owner,
                        &gents_protocol::event_delivery::EventConsumer::CallbackBinding {
                            binding_id: "bind-backlog".into(),
                        },
                        "BacklogWork",
                        through,
                        false,
                    )
                    .await
                })
            })
            .await
            .unwrap()
    }

    let backlog = Backlog::registered().await;
    let agent = fixture_agent_access(&backlog.node, FIXTURE_AGENT_NONCE);
    let seeded = backlog.cursor().await;
    let doc_id = backlog.create("pending-claim").await;
    let arrival = agent
        .execute(&format!(
            "{{ _documentArrivals(collection: \"BacklogWork\", after: \"{}\", limit: 128) {{ head }} }}",
            gents_store::graphql::escape_graphql_string(&seeded)
        ))
        .await
        .unwrap();
    let through = arrival["data"]["_documentArrivals"]["head"]
        .as_str()
        .unwrap();
    let (binding, _, callback, _, generation) = backlog.load_config().await;
    let invocation = CallbackInvocationDoc {
        idempotency_key: gents_protocol::trigger_delivery::idempotency_key(
            &binding.binding_id,
            "BacklogWork",
            &doc_id,
        ),
        ..backlog.backlog_invocation(
            uuid::Uuid::new_v4().to_string(),
            doc_id.clone(),
            Some(generation),
            None,
        )
    };
    let invocation =
        super::documents::create_pending_invocation(&backlog.node, &agent, &invocation)
            .await
            .unwrap();
    for case in gents_lean_vocab::families::household_callback_claim_checkpoint::cases() {
        if case.input.claim_time {
            assert!(super::claim::claim_invocation(
                &backlog.node,
                &agent,
                &backlog.owner,
                &invocation,
                &callback,
                None,
                None
            )
            .await
            .unwrap()
            .is_some());
        }
        let advanced = checkpoint(&agent, &backlog.owner, through).await;
        assert_eq!(
            backlog.cursor().await,
            if advanced { through } else { seeded.as_str() }
        );
        case.check(advanced);
    }
    backlog.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn document_written_before_engine_start_fires_once_and_skips_reserved_bindings() {
    let backlog = Backlog::registered().await;
    let pending = backlog.create("pending").await;
    backlog.start_engine().await;
    assert_eq!(backlog.invoked().await, vec![pending.clone()]);
    backlog.start_engine().await;
    assert_eq!(backlog.invoked().await, vec![pending]);
    assert!(!backlog.invoked().await.contains(&backlog.history));

    let reserved = format!("graph-trigger-{}-{}", "a".repeat(64), "b".repeat(16));
    backlog.add_binding(&reserved).await;
    backlog.add_binding("ordinary").await;
    let ids: Vec<String> = super::documents::list_enabled_bindings(&backlog.node, &backlog.owner)
        .await
        .expect("bindings")
        .into_iter()
        .map(|binding| binding.binding_id)
        .collect();
    assert_eq!(ids, vec!["bind-backlog".to_owned(), "ordinary".to_owned()]);
    backlog.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn one_delivery_pass_drains_a_backlog_beyond_one_journal_page() {
    let backlog = Backlog::registered().await;
    let mut written = Vec::new();
    for index in 0..130 {
        written.push(backlog.create(&format!("work-{index}")).await);
    }
    written.sort();
    backlog.start_engine().await;
    assert_eq!(backlog.invoked().await, written);
    backlog.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn callback_admission_traces_match_the_durable_model() {
    use gents_lean_vocab::families::callback_admission_trace as trace;
    for case in gents_lean_vocab::families::callback_admission_trace::cases::<String>() {
        let backlog = Backlog::registered().await;
        let pending = backlog.create("pending").await;
        let seeded = backlog.cursor().await;
        let snapshot =
            super::documents::load_binding(&backlog.node, "bind-backlog", &backlog.owner)
                .await
                .unwrap()
                .unwrap();
        let mut observed = Vec::new();
        for step in &case.input.steps {
            let admitted = match step.as_str() {
                "admit" => {
                    let mut crashed = backlog.engine();
                    crashed.reconcile_bindings().await;
                    Some(
                        crashed
                            .materialize_for_binding(&snapshot, "BacklogWork", &pending, false)
                            .await
                            .unwrap(),
                    )
                }
                "edit" => {
                    backlog
                        .access
                        .write(
                            "test.backlog_edit",
                            &format!(
                                "mutation {{ update_BacklogWork(docID: \"{}\", input: {{label: \"edited\"}}) {{ _docID }} }}",
                                gents_store::graphql::escape_graphql_string(&pending)
                            ),
                        )
                        .await
                        .unwrap();
                    None
                }
                "disable" => {
                    backlog
                        .access
                        .write(
                            "test.backlog_disable",
                            r#"mutation { update_CallbackBinding(filter: {binding_id: {_eq: "bind-backlog"}}, input: {enabled: false}) { _docID } }"#,
                        )
                        .await
                        .unwrap();
                    None
                }
                "restart" => {
                    backlog.start_engine().await;
                    None
                }
                other => panic!("unknown callback step {other}"),
            };
            let invoked = backlog.invoked().await;
            assert!(!invoked.contains(&backlog.history), "{:?}", case.input);
            observed.push(trace::CallbackObservation {
                admitted,
                invocations: invoked.len() as u64,
                checkpointed: backlog.cursor().await != seeded,
            });
        }
        case.check(observed);
        backlog.node.shutdown().await.expect("node shutdown");
    }
}

#[test]
fn callback_artifact_identity_and_output_are_host_validated() {
    let artifact = wat_returns_json(r#"{"abi":1,"actions":[]}"#);
    let mut module = module_doc(&artifact, &json!({}), "did:key:zTrusted");
    validate_callback_module(&module, &trusted("did:key:zTrusted")).unwrap();
    module.canonical_args = Some(r#"{"forged":true}"#.into());
    assert!(validate_callback_module(&module, &trusted("did:key:zTrusted")).is_err());
    module = module_doc(&artifact, &json!({}), "did:key:zTrusted");
    module.abi_version = Some(99);
    assert!(validate_callback_module(&module, &trusted("did:key:zTrusted")).is_err());

    let trap = gents_pack::plugin::test_fixtures::build_plugin_afb(
        r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
    );
    let module = module_doc(&trap, &json!({}), "did:key:zTrusted");
    assert!(plan_from_module(&module, &json!({}), &BTreeSet::new()).is_err());
    let malformed = wat_returns_json("not JSON");
    let module = module_doc(&malformed, &json!({}), "did:key:zTrusted");
    assert!(plan_from_module(&module, &json!({}), &BTreeSet::new()).is_err());
}

#[nuclei::test]
async fn callback_parent_requires_the_selected_authenticated_agent() {
    use gents_store::identity::{KeyIdentity, NodeIdentity};

    let home = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None).unwrap();
    let db = test_node("callback-parent").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    super::grant_test_node_administrator(&node, user.did()).await;
    let agent = fixture_agent_did(FIXTURE_AGENT_NONCE);
    let foreign = identity::Did::new(user.did()).unwrap();
    let foreign_access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), foreign.clone());
    let visible = foreign_access
        .execute("{ Agent { _docID } }")
        .await
        .unwrap();
    assert_eq!(visible["data"]["Agent"].as_array().unwrap().len(), 1);

    for (index, case) in gents_lean_vocab::families::callback_parent_actor::cases()
        .into_iter()
        .enumerate()
    {
        let selected = match case.input.selected.as_str() {
            "selected" => agent.clone(),
            other => panic!("unknown modeled selected Agent {other}"),
        };
        let actor = match case.input.actor.as_deref() {
            Some("selected") => Some(identity::Did::new(&agent).unwrap()),
            Some("foreign") => Some(foreign.clone()),
            None => None,
            Some(other) => panic!("unknown modeled actor {other}"),
        };
        let result = CallbackResultDoc {
            agent_did: selected,
            ..sample_result(
                &format!("actor-case-{index}"),
                &format!("actor-invocation-{index}"),
                owner,
            )
        };
        let selected_access = match actor {
            Some(actor) if actor.as_str() == agent => {
                fixture_agent_access(&node, FIXTURE_AGENT_NONCE)
            }
            Some(actor) => gents_store::config_client::ConfigAccess::local_as(node.clone(), actor),
            None => gents_store::config_client::ConfigAccess::local(node.clone()),
        };
        let written = selected_access
            .transact_write("test.callback_parent_actor", |txn| {
                let result = &result;
                Box::pin(super::documents::create_callback_result_in_txn(txn, result))
            })
            .await;
        case.check(written.is_ok());
    }
    let results = fixture_agent_access(&node, FIXTURE_AGENT_NONCE)
        .execute("{ CallbackResult { result_id } }")
        .await
        .unwrap();
    assert_eq!(
        results["data"]["CallbackResult"].as_array().unwrap().len(),
        1
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn callback_recovery_skips_disabled_agents_and_caches_non_retryable_failures() {
    use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

    let db = super::test_node_builder("callback-skip-disabled-and-cache").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;

    let disabled_did = "did:key:zDisabledCallbackAgent";
    let unresolved_did = "did:key:zUnresolvedCallbackAgent";
    let local_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(owner).unwrap(),
    );
    local_access
        .write(
            "test.callback.seed_disabled_agent",
            &format!(
                r#"mutation {{ create_Agent(input: {{ node_did: "{}", agent_did: "{}", creation_nonce: "disabled-nonce", inference_profile_id: "fixture-profile", enabled: false }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(owner),
                gents_store::graphql::escape_graphql_string(disabled_did),
            ),
        )
        .await
        .unwrap();

    let enabled_agent =
        gents_store::test_support::fixture_agent(gents_store::test_support::FIXTURE_AGENT_NONCE);
    let mut unavailable_agents = rapidhash::RapidHashMap::default();
    unavailable_agents.insert(
        enabled_agent.did().to_owned(),
        crate::triggers::runtime_snapshot::UnavailableAgent::new(
            AgentReadinessUnavailableReason::RuntimeConfigurationInvalid,
            "enabled watched fixture agent",
        )
        .with_watcher_identity(enabled_agent.clone()),
    );
    unavailable_agents.insert(
        disabled_did.to_owned(),
        crate::triggers::runtime_snapshot::UnavailableAgent::new(
            AgentReadinessUnavailableReason::AgentDisabled,
            "disabled core-pack agent",
        ),
    );
    unavailable_agents.insert(
        unresolved_did.to_owned(),
        crate::triggers::runtime_snapshot::UnavailableAgent::new(
            AgentReadinessUnavailableReason::BackendDisabled,
            "unresolved agent without watcher identity",
        ),
    );
    let snapshot = Arc::new(crate::triggers::runtime_snapshot::ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation: 1,
        node: None,
        local_did: owner.to_owned(),
        workspace_root_revision: None,
        default_agent_did: enabled_agent.did().to_owned(),
        agents: Default::default(),
        tool_surfaces: Default::default(),
        tool_configs: Default::default(),
        backend_admission_configs: Default::default(),
        unavailable_agents,
        active_schedules: Default::default(),
        unavailable_schedules: Default::default(),
        active_event_triggers: Default::default(),
        unavailable_event_triggers: Default::default(),
        active_tasks: Default::default(),
        dispatchers: Default::default(),
        agent_executor_capacities: Default::default(),
    });
    let (_tx, rx) = nuclei::sync::watch::channel(snapshot);
    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine = super::CallbackEngine::new(node.clone(), owner.to_owned(), None, cancel);
    engine.snapshots = Some(rx);

    let scanned_dids = engine
        .watcher_agent_accesses()
        .unwrap()
        .into_iter()
        .map(|(did, _)| did)
        .collect::<Vec<_>>();
    assert_eq!(
        scanned_dids,
        vec![enabled_agent.did().to_owned()],
        "disabled and unresolved agents must never be scanned"
    );

    let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let mut failed_inv = sample_invocation("inv-non-retryable", owner, "src-doc-1");
    let created = super::create_pending_invocation(&node, &access, &failed_inv)
        .await
        .unwrap();
    failed_inv = created;
    failed_inv.lifecycle_state = LIFECYCLE_FAILED.to_owned();
    failed_inv.attempts = Some(3);
    assert!(
        super::update_invocation(&access, &failed_inv, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );

    let plugins = Arc::new(gents_plugin_exec::executor::PluginExecutor::default());
    let outcome = super::recover_local_invocations(&node, owner, None, &plugins, &mut engine)
        .await
        .unwrap();
    assert!(!outcome.has_open_work);
    assert!(outcome.next_retry_at.is_none());
    let key = (
        "inv-non-retryable".to_owned(),
        3i64,
        LIFECYCLE_FAILED.to_owned(),
    );
    assert!(
        engine.is_non_retryable_failed(&key),
        "non-retryable failed invocation must be cached so subsequent sweeps skip it"
    );
    engine.clear_non_retryable_failed();
    assert!(!engine.is_non_retryable_failed(&key));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn load_cursor_is_readonly_and_scoped_recovery_inspects_only_changed_invocations() {
    let db = test_node("callback-cursor-repair-scoped").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let agent_did = fixture_agent_did(FIXTURE_AGENT_NONCE);

    super::seed_test_configuration(
        &node,
        owner,
        vec![
            (
                gents_store::collection::Collection::Callback,
                json!({"callback_id":"cb-1","handler":{"kind":"built_in","emitter":"create_workspace"},"capabilities":["create_workspace"],"enabled":true}),
            ),
            (
                gents_store::collection::Collection::EventSource,
                json!({"event_source_id":"events-cursor","source_collection":"WorkUnit","event_kind":"created"}),
            ),
            (
                gents_store::collection::Collection::CallbackBinding,
                json!({"binding_id":"bind-1","agent_did":agent_did,"event_source_id":"events-cursor","callback_id":"cb-1","input_fields":["work_unit_id"],"enabled":true}),
            ),
        ],
    )
    .await;
    let source_doc = super::documents::load_event_source(&node, "events-cursor", owner)
        .await
        .unwrap()
        .unwrap();
    let cancel_cursor = nuclei::sync::CancellationToken::new();
    let mut engine_cursor =
        super::CallbackEngine::new(node.clone(), owner.to_owned(), None, cancel_cursor);
    engine_cursor.snapshots = Some(super::test_snapshot());
    let mut cursor_binding = binding();
    cursor_binding.node_did = owner.to_owned();
    cursor_binding.event_source_id = "events-cursor".to_owned();
    let initial_cursor = engine_cursor
        .load_cursor(&cursor_binding, &source_doc)
        .await
        .expect("seed cursor");
    assert!(!initial_cursor.is_empty());
    let cached_cursor = engine_cursor
        .load_cursor(&cursor_binding, &source_doc)
        .await
        .expect("readonly cursor read");
    assert_eq!(cached_cursor, initial_cursor);

    let mut target_inv = sample_invocation("inv-scoped-target", owner, "src-target");
    target_inv = super::create_pending_invocation(&node, &access, &target_inv)
        .await
        .unwrap();
    target_inv.lifecycle_state = LIFECYCLE_FAILED.to_owned();
    target_inv.attempts = Some(3);
    assert!(
        super::update_invocation(&access, &target_inv, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );

    let mut untouched_inv = sample_invocation("inv-scoped-untouched", owner, "src-untouched");
    untouched_inv = super::create_pending_invocation(&node, &access, &untouched_inv)
        .await
        .unwrap();
    untouched_inv.lifecycle_state = LIFECYCLE_FAILED.to_owned();
    untouched_inv.attempts = Some(3);
    assert!(
        super::update_invocation(&access, &untouched_inv, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );

    let target_doc_resp = access
        .execute(r#"{ CallbackInvocation(filter: { invocation_id: { _eq: "inv-scoped-target" } }) { _docID } }"#)
        .await
        .unwrap();
    let target_doc_id = target_doc_resp["data"]["CallbackInvocation"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();

    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine = super::CallbackEngine::new(node.clone(), owner.to_owned(), None, cancel);
    engine.snapshots = Some(super::test_snapshot());
    let plugins = Arc::new(gents_plugin_exec::executor::PluginExecutor::default());
    let changed_ids = vec![target_doc_id];
    let outcome = super::run::recover_changed_invocations(
        &node,
        owner,
        None,
        &plugins,
        &mut engine,
        &changed_ids,
    )
    .await
    .expect("scoped recovery succeeds");
    assert!(!outcome.has_open_work);
    assert!(
        engine.is_non_retryable_failed(&(
            "inv-scoped-target".to_owned(),
            3i64,
            LIFECYCLE_FAILED.to_owned(),
        )),
        "changed invocation must be inspected by scoped recovery"
    );
    assert!(
        !engine.is_non_retryable_failed(&(
            "inv-scoped-untouched".to_owned(),
            3i64,
            LIFECYCLE_FAILED.to_owned(),
        )),
        "unrelated failed invocation must not be scanned by scoped recovery"
    );

    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn unsaturated_lifecycle_batch_stays_scoped_and_skips_unrelated_invocations() {
    let db = test_node("callback-lifecycle-scoped").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);

    let mut target_inv = sample_invocation("inv-target", owner, "src-target");
    target_inv = super::create_pending_invocation(&node, &access, &target_inv)
        .await
        .unwrap();
    target_inv.lifecycle_state = LIFECYCLE_FAILED.to_owned();
    target_inv.attempts = Some(3);
    assert!(
        super::update_invocation(&access, &target_inv, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );

    let mut untouched_inv = sample_invocation("inv-untouched", owner, "src-untouched");
    untouched_inv = super::create_pending_invocation(&node, &access, &untouched_inv)
        .await
        .unwrap();
    untouched_inv.lifecycle_state = LIFECYCLE_FAILED.to_owned();
    untouched_inv.attempts = Some(3);
    assert!(
        super::update_invocation(&access, &untouched_inv, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );

    let target_doc_resp = access
        .execute(r#"{ CallbackInvocation(filter: { invocation_id: { _eq: "inv-target" } }) { _docID } }"#)
        .await
        .unwrap();
    let target_doc_id = target_doc_resp["data"]["CallbackInvocation"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();

    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine =
        super::CallbackEngine::new(node.clone(), owner.to_owned(), None, cancel.clone());
    engine.snapshots = Some(super::test_snapshot());
    let workers = super::workers::CallbackWorkers::new(2, cancel);
    assert!(!workers.is_saturated());
    engine.slot_freed = Some(workers.subscribe_slot_freed());
    engine.workers = Some(workers);
    engine.ensure_lifecycle_subscription();

    let invocation_collection_id = engine
        .invocation_collection_id
        .clone()
        .expect("CallbackInvocation collection id");
    let batch = events::DocumentChangeBatch {
        resync_required: false,
        updates: 1,
        changes: vec![events::DocumentChange {
            collection_id: invocation_collection_id,
            doc_id: target_doc_id,
            has_local_write: true,
        }],
    };
    super::handle_lifecycle_batch(&mut engine, batch).await;

    assert!(
        engine.is_non_retryable_failed(&(
            "inv-target".to_owned(),
            3i64,
            LIFECYCLE_FAILED.to_owned(),
        )),
        "changed invocation in lifecycle batch must be inspected"
    );
    assert!(
        !engine.is_non_retryable_failed(&(
            "inv-untouched".to_owned(),
            3i64,
            LIFECYCLE_FAILED.to_owned(),
        )),
        "unrelated failed invocation must stay skipped by unsaturated lifecycle batch"
    );

    engine.workers.as_ref().unwrap().drain().await;
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn callback_read_access_trace_matches_lean() {
    use gents_lean_vocab::families::event_delivery_read_access_read_access_trace as wire;
    use gents_protocol::event_delivery::EventConsumer;
    use gents_store::config_client::ConfigAccess;
    use gents_store::identity::ApplicationPolicy;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum TraceStep {
        Observe,
        Grant,
        Revoke,
    }

    let db = test_node("callback-read-access-trace").await;
    let node = db.node.clone();
    let owner = db.node_identity.did().to_owned();
    super::seed_test_agent(&node, &owner).await;

    let writer_access = fixture_agent_access(
        &node,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let writer_did = identity::Did::new(writer_access.actor_did().unwrap()).unwrap();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(&owner).unwrap());
    for permission in [
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
        gents_store::config_client::NodePermission::DacRelationAdd,
        gents_store::config_client::NodePermission::DacRelationDelete,
    ] {
        node_access
            .grant_node_permission(&writer_did, permission)
            .await
            .unwrap();
    }

    let policy: ApplicationPolicy = serde_json::from_value(json!({
        "name": "ScopedReadTrace",
        "resources": [{
            "name": "item",
            "relations": [{ "name": "reader", "types": ["actor"] }],
            "permissions": [
                { "name": "read", "relations": ["reader"] },
                { "name": "update", "relations": [] },
                { "name": "delete", "relations": [] }
            ]
        }]
    }))
    .unwrap();
    let policy_id = node_access
        .ensure_document_policy(&policy.yaml())
        .await
        .unwrap();
    node.add_collection(&format!(
        r#"type ScopedItem @policy(id: "{policy_id}", resource: "item") {{
            kind: String @index
            label: String
        }}"#
    ))
    .await
    .unwrap();

    let agent_did = fixture_agent_did(FIXTURE_AGENT_NONCE);
    let agent_access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let agent_did_parsed = identity::Did::new(&agent_did).unwrap();

    for (idx, case) in wire::cases::<TraceStep>().into_iter().enumerate() {
        let source_id = format!("scoped-src-{idx}");
        let callback_id = format!("scoped-cb-{idx}");
        let binding_id = format!("scoped-bind-{idx}");
        let mut source = json!({
            "event_source_id": source_id,
            "node_did": owner,
            "source_collection": "ScopedItem",
            "event_kind": "created",
        });
        if case.input.has_filter {
            source["filter"] = json!(r#"{ kind: { _eq: "ready" } }"#);
        }
        let cb = json!({
            "callback_id": callback_id,
            "node_did": owner,
            "handler": {
                "kind": "built_in",
                "emitter": "create_workspace",
                "workspace_agents": {
                    "writer_agent_did": agent_did,
                    "integrator_agent_did": agent_did
                }
            },
            "capabilities": ["create_workspace"]
        });
        let bind = json!({
            "binding_id": binding_id,
            "node_did": owner,
            "agent_did": agent_did,
            "event_source_id": source_id,
            "callback_id": callback_id,
            "input_fields": ["kind", "label"]
        });
        super::seed_test_configuration(
            &node,
            &owner,
            vec![
                (gents_store::collection::Collection::EventSource, source),
                (gents_store::collection::Collection::Callback, cb),
                (gents_store::collection::Collection::CallbackBinding, bind),
            ],
        )
        .await;

        let cancel = nuclei::sync::CancellationToken::new();
        let mut engine = super::CallbackEngine::new(node.clone(), owner.clone(), None, cancel);
        engine.snapshots = Some(super::test_snapshot());
        engine.reconcile_bindings().await;
        engine.deliver_arrivals(Some("ScopedItem")).await;

        let consumer = EventConsumer::CallbackBinding {
            binding_id: binding_id.clone(),
        };
        let initial_after = agent_access
            .transact_readonly("test.read_access.initial_cursor", |txn| {
                let owner = &owner;
                let consumer = &consumer;
                Box::pin(async move {
                    gents_documents::event_source_cursor::load_for_source(
                        txn,
                        owner,
                        consumer,
                        "ScopedItem",
                    )
                    .await
                })
            })
            .await
            .unwrap()
            .expect("seeded callback cursor")
            .cursor
            .after;

        let kind_val = if case.input.matches_filter {
            "ready"
        } else {
            "other"
        };
        let created = writer_access
            .write(
                "test.read_access.create_item",
                &format!(
                    r#"mutation {{ create_ScopedItem(input: {{ kind: "{kind_val}", label: "case-{idx}" }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        let doc_id = gents_store::graphql::created_doc_id(&created, "ScopedItem").unwrap();

        let mut granted = false;
        if case.input.initially_readable {
            writer_access
                .transact_write("test.read_access.initial_grant", |txn| {
                    let doc_id = &doc_id;
                    let agent_did_parsed = &agent_did_parsed;
                    Box::pin(async move {
                        txn.add_actor_relationship("ScopedItem", doc_id, "reader", agent_did_parsed)
                            .await
                    })
                })
                .await
                .unwrap();
            granted = true;
        }

        let mut observations = Vec::with_capacity(case.input.steps.len());
        for step in &case.input.steps {
            match step {
                TraceStep::Grant => {
                    if !granted {
                        writer_access
                            .transact_write("test.read_access.grant", |txn| {
                                let doc_id = &doc_id;
                                let agent_did_parsed = &agent_did_parsed;
                                Box::pin(async move {
                                    txn.add_actor_relationship(
                                        "ScopedItem",
                                        doc_id,
                                        "reader",
                                        agent_did_parsed,
                                    )
                                    .await
                                })
                            })
                            .await
                            .unwrap();
                        granted = true;
                    }
                }
                TraceStep::Revoke => {
                    if granted {
                        writer_access
                            .transact_write("test.read_access.revoke", |txn| {
                                let doc_id = &doc_id;
                                let agent_did_parsed = &agent_did_parsed;
                                Box::pin(async move {
                                    txn.delete_actor_relationship(
                                        "ScopedItem",
                                        doc_id,
                                        "reader",
                                        agent_did_parsed,
                                    )
                                    .await
                                })
                            })
                            .await
                            .unwrap();
                        granted = false;
                    }
                }
                TraceStep::Observe => {
                    engine.deliver_arrivals(Some("ScopedItem")).await;
                    let key = gents_protocol::trigger_delivery::idempotency_key(
                        &binding_id,
                        "ScopedItem",
                        &doc_id,
                    );
                    let rows = agent_access
                        .execute(&format!(
                            r#"{{ CallbackInvocation(filter: {{ owner_node_did: {{ _eq: "{}" }}, idempotency_key: {{ _eq: "{}" }} }}, limit: 2) {{ _docID claimed_at }} }}"#,
                            gents_store::graphql::escape_graphql_string(&owner),
                            gents_store::graphql::escape_graphql_string(&key),
                        ))
                        .await
                        .unwrap();
                    if let Some(row) = rows["data"]["CallbackInvocation"]
                        .as_array()
                        .and_then(|arr| arr.first())
                    {
                        if row["claimed_at"].is_null() {
                            let inv_doc_id = row["_docID"].as_str().unwrap();
                            agent_access
                                .write(
                                    "test.read_access.claim_invocation",
                                    &format!(
                                        r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "claimed", claimed_at: "2026-01-01T00:00:00Z", claimed_callback: "{{}}" }}) {{ _docID }} }}"#,
                                        gents_store::graphql::escape_graphql_string(inv_doc_id),
                                    ),
                                )
                                .await
                                .unwrap();
                            engine.deliver_arrivals(Some("ScopedItem")).await;
                        }
                    }
                }
            }

            let admitted = agent_access
                .transact_readonly("test.read_access.check_admitted", |txn| {
                    let owner = &owner;
                    let consumer = &consumer;
                    let doc_id = &doc_id;
                    Box::pin(async move {
                        gents_documents::event_source_cursor::arrival_admitted(
                            txn,
                            owner,
                            consumer,
                            "ScopedItem",
                            doc_id,
                        )
                        .await
                    })
                })
                .await
                .unwrap();
            let current_after = agent_access
                .transact_readonly("test.read_access.current_cursor", |txn| {
                    let owner = &owner;
                    let consumer = &consumer;
                    Box::pin(async move {
                        gents_documents::event_source_cursor::load_for_source(
                            txn,
                            owner,
                            consumer,
                            "ScopedItem",
                        )
                        .await
                    })
                })
                .await
                .unwrap()
                .expect("callback cursor")
                .cursor
                .after;
            let remaining = writer_access
                .execute(&format!(
                    r#"{{ _documentArrivals(collection: "ScopedItem", after: "{}", limit: 128) {{ entries {{ docID }} }} }}"#,
                    gents_store::graphql::escape_graphql_string(&current_after),
                ))
                .await
                .unwrap();
            let still_pending = remaining["data"]["_documentArrivals"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["docID"].as_str() == Some(doc_id.as_str()));
            observations.push(wire::StepObservation {
                settled: !still_pending,
                admitted,
                cursor_advanced: current_after != initial_after,
            });
        }
        case.check(observations);

        // Disable the binding so subsequent cases don't observe later docs.
        node_access
            .write(
                "test.read_access.disable_binding",
                &format!(
                    r#"mutation {{ update_CallbackBinding(filter: {{ binding_id: {{ _eq: "{binding_id}" }} }}, input: {{ enabled: false }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
    }

    // Verify multi-doc non-starvation AND NAC-admin ManagedAgentSigner DAC enforcement:
    // An earlier unreadable doc holds the durable cursor back without starving a later
    // readable doc, even when the callback's Agent holds NAC admin on the node.
    node_access
        .grant_node_admin(&agent_did_parsed)
        .await
        .unwrap();

    let source_id = "scoped-src-nonstarve";
    let callback_id = "scoped-cb-nonstarve";
    let binding_id = "scoped-bind-nonstarve";
    super::seed_test_configuration(
        &node,
        &owner,
        vec![
            (
                gents_store::collection::Collection::EventSource,
                json!({
                    "event_source_id": source_id,
                    "node_did": owner,
                    "source_collection": "ScopedItem",
                    "event_kind": "created",
                    "filter": r#"{ kind: { _eq: "ready" } }"#,
                }),
            ),
            (
                gents_store::collection::Collection::Callback,
                json!({
                    "callback_id": callback_id,
                    "node_did": owner,
                    "handler": {
                        "kind": "built_in",
                        "emitter": "create_workspace",
                        "workspace_agents": {
                            "writer_agent_did": agent_did,
                            "integrator_agent_did": agent_did
                        }
                    },
                    "capabilities": ["create_workspace"]
                }),
            ),
            (
                gents_store::collection::Collection::CallbackBinding,
                json!({
                    "binding_id": binding_id,
                    "node_did": owner,
                    "agent_did": agent_did,
                    "event_source_id": source_id,
                    "callback_id": callback_id,
                    "input_fields": ["kind", "label"]
                }),
            ),
        ],
    )
    .await;

    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine = super::CallbackEngine::new(node.clone(), owner.clone(), None, cancel);
    engine.snapshots = Some(super::test_snapshot());
    engine.reconcile_bindings().await;
    engine.deliver_arrivals(Some("ScopedItem")).await;

    let consumer = EventConsumer::CallbackBinding {
        binding_id: binding_id.to_owned(),
    };
    let cursor_before = agent_access
        .transact_readonly("test.nonstarve.cursor_before", |txn| {
            let owner = &owner;
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::load_for_source(
                    txn,
                    owner,
                    consumer,
                    "ScopedItem",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap()
        .cursor
        .after;

    // Create doc_hidden (NOT granted to agent) followed by doc_visible (granted to agent).
    let created_hidden = writer_access
        .write(
            "test.nonstarve.create_hidden",
            r#"mutation { create_ScopedItem(input: { kind: "ready", label: "secret" }) { _docID } }"#,
        )
        .await
        .unwrap();
    let doc_hidden = gents_store::graphql::created_doc_id(&created_hidden, "ScopedItem").unwrap();

    let created_visible = writer_access
        .write(
            "test.nonstarve.create_visible",
            r#"mutation { create_ScopedItem(input: { kind: "ready", label: "public-to-agent" }) { _docID } }"#,
        )
        .await
        .unwrap();
    let doc_visible = gents_store::graphql::created_doc_id(&created_visible, "ScopedItem").unwrap();
    writer_access
        .transact_write("test.nonstarve.grant_visible", |txn| {
            let doc_visible = &doc_visible;
            let agent_did_parsed = &agent_did_parsed;
            Box::pin(async move {
                txn.add_actor_relationship("ScopedItem", doc_visible, "reader", agent_did_parsed)
                    .await
            })
        })
        .await
        .unwrap();

    engine.deliver_arrivals(Some("ScopedItem")).await;

    // Only doc_visible must have materialized; doc_hidden must NOT leak even though
    // the agent has NAC admin, and the cursor must stay at cursor_before.
    let key_hidden =
        gents_protocol::trigger_delivery::idempotency_key(binding_id, "ScopedItem", &doc_hidden);
    let key_visible =
        gents_protocol::trigger_delivery::idempotency_key(binding_id, "ScopedItem", &doc_visible);
    let hidden_rows = agent_access
        .execute(&format!(
            r#"{{ CallbackInvocation(filter: {{ idempotency_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&key_hidden),
        ))
        .await
        .unwrap();
    assert!(
        hidden_rows["data"]["CallbackInvocation"]
            .as_array()
            .unwrap()
            .is_empty(),
        "NAC-admin agent with ManagedAgentSigner must not read ungranted source doc"
    );
    let visible_rows = agent_access
        .execute(&format!(
            r#"{{ CallbackInvocation(filter: {{ idempotency_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&key_visible),
        ))
        .await
        .unwrap();
    let visible_inv_doc = visible_rows["data"]["CallbackInvocation"][0]["_docID"]
        .as_str()
        .expect("later readable doc must not be starved by earlier hidden doc")
        .to_owned();
    // Claim visible invocation and verify cursor still stays pinned before doc_hidden.
    agent_access
        .write(
            "test.nonstarve.claim_visible",
            &format!(
                r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "claimed", claimed_at: "2026-01-01T00:00:00Z", claimed_callback: "{{}}" }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&visible_inv_doc),
            ),
        )
        .await
        .unwrap();
    engine.deliver_arrivals(Some("ScopedItem")).await;
    let cursor_while_hidden = agent_access
        .transact_readonly("test.nonstarve.cursor_while_hidden", |txn| {
            let owner = &owner;
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::load_for_source(
                    txn,
                    owner,
                    consumer,
                    "ScopedItem",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap()
        .cursor
        .after;
    assert_eq!(
        cursor_while_hidden, cursor_before,
        "durable cursor must not advance past earlier hidden arrival"
    );

    // Grant doc_hidden after observation -> now it delivers, claims, and advances cursor past both!
    writer_access
        .transact_write("test.nonstarve.grant_hidden", |txn| {
            let doc_hidden = &doc_hidden;
            let agent_did_parsed = &agent_did_parsed;
            Box::pin(async move {
                txn.add_actor_relationship("ScopedItem", doc_hidden, "reader", agent_did_parsed)
                    .await
            })
        })
        .await
        .unwrap();
    engine.deliver_arrivals(Some("ScopedItem")).await;
    let hidden_rows = agent_access
        .execute(&format!(
            r#"{{ CallbackInvocation(filter: {{ idempotency_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&key_hidden),
        ))
        .await
        .unwrap();
    let hidden_inv_doc = hidden_rows["data"]["CallbackInvocation"][0]["_docID"]
        .as_str()
        .expect("grant-after-observation must deliver previously hidden doc")
        .to_owned();
    agent_access
        .write(
            "test.nonstarve.claim_hidden",
            &format!(
                r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "claimed", claimed_at: "2026-01-01T00:00:00Z", claimed_callback: "{{}}" }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&hidden_inv_doc),
            ),
        )
        .await
        .unwrap();
    engine.deliver_arrivals(Some("ScopedItem")).await;
    let cursor_after_grant = agent_access
        .transact_readonly("test.nonstarve.cursor_after_grant", |txn| {
            let owner = &owner;
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::load_for_source(
                    txn,
                    owner,
                    consumer,
                    "ScopedItem",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap()
        .cursor
        .after;
    assert_ne!(
        cursor_after_grant, cursor_before,
        "durable cursor must advance once earlier hidden doc is granted and admitted"
    );

    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn hidden_earlier_arrival_does_not_cause_transaction_storm_on_rescan() {
    use gents_protocol::event_delivery::EventConsumer;
    use gents_store::config_client::{ConfigAccess, NodePermission};
    use gents_store::identity::ApplicationPolicy;

    let db = test_node("callback-no-txn-storm").await;
    let node = db.node.clone();
    let owner = db.node_identity.did().to_owned();
    super::seed_test_agent(&node, &owner).await;

    let writer_access = fixture_agent_access(
        &node,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let writer_did = identity::Did::new(writer_access.actor_did().unwrap()).unwrap();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(&owner).unwrap());
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        node_access
            .grant_node_permission(&writer_did, permission)
            .await
            .unwrap();
    }

    let policy: ApplicationPolicy = serde_json::from_value(json!({
        "name": "StormPolicy",
        "resources": [{
            "name": "item",
            "relations": [{ "name": "reader", "types": ["actor"] }],
            "permissions": [
                { "name": "read", "relations": ["reader"] },
                { "name": "update", "relations": [] },
                { "name": "delete", "relations": [] }
            ]
        }]
    }))
    .unwrap();
    let policy_id = node_access
        .ensure_document_policy(&policy.yaml())
        .await
        .unwrap();
    node.add_collection(&format!(
        r#"type StormItem @policy(id: "{policy_id}", resource: "item") {{
            kind: String @index
            seq: Int
        }}"#
    ))
    .await
    .unwrap();

    let agent_did = fixture_agent_did(FIXTURE_AGENT_NONCE);
    let agent_access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let agent_did_parsed = identity::Did::new(&agent_did).unwrap();

    let binding_id = "storm-bind";
    super::seed_test_configuration(
        &node,
        &owner,
        vec![
            (
                gents_store::collection::Collection::EventSource,
                json!({
                    "event_source_id": "storm-src",
                    "node_did": owner,
                    "source_collection": "StormItem",
                    "event_kind": "created",
                    "filter": r#"{ kind: { _eq: "ready" } }"#,
                }),
            ),
            (
                gents_store::collection::Collection::Callback,
                json!({
                    "callback_id": "storm-cb",
                    "node_did": owner,
                    "handler": {
                        "kind": "built_in",
                        "emitter": "create_workspace",
                        "workspace_agents": {
                            "writer_agent_did": agent_did,
                            "integrator_agent_did": agent_did
                        }
                    },
                    "capabilities": ["create_workspace"]
                }),
            ),
            (
                gents_store::collection::Collection::CallbackBinding,
                json!({
                    "binding_id": binding_id,
                    "node_did": owner,
                    "agent_did": agent_did,
                    "event_source_id": "storm-src",
                    "callback_id": "storm-cb",
                    "input_fields": ["kind", "seq"]
                }),
            ),
        ],
    )
    .await;

    let cancel = nuclei::sync::CancellationToken::new();
    let mut engine = super::CallbackEngine::new(node.clone(), owner.clone(), None, cancel);
    engine.snapshots = Some(super::test_snapshot());
    engine.reconcile_bindings().await;
    engine.deliver_arrivals(Some("StormItem")).await;

    // Slot 1: permanently unreadable initially.
    let hidden_created = writer_access
        .write(
            "test.storm.create_hidden",
            r#"mutation { create_StormItem(input: { kind: "ready", seq: 0 }) { _docID } }"#,
        )
        .await
        .unwrap();
    let hidden_doc_id = gents_store::graphql::created_doc_id(&hidden_created, "StormItem").unwrap();

    // Slots 2..=11: readable (mix of matching and filter-miss).
    let mut matching_doc_ids = Vec::new();
    for seq in 1..=10 {
        let kind = if seq % 2 == 0 { "ready" } else { "ignored" };
        let created = writer_access
            .write(
                "test.storm.create_visible",
                &format!(
                    r#"mutation {{ create_StormItem(input: {{ kind: "{kind}", seq: {seq} }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        let doc_id = gents_store::graphql::created_doc_id(&created, "StormItem").unwrap();
        writer_access
            .transact_write("test.storm.grant_visible", |txn| {
                let doc_id = &doc_id;
                let agent_did_parsed = &agent_did_parsed;
                Box::pin(async move {
                    txn.add_actor_relationship("StormItem", doc_id, "reader", agent_did_parsed)
                        .await
                })
            })
            .await
            .unwrap();
        if kind == "ready" {
            matching_doc_ids.push(doc_id);
        }
    }

    // First scan delivers the 5 matching docs and settles the 5 filter-miss docs.
    // Because slot 1 is hidden on the page, zero doomed checkpoint writes may run.
    engine.arrival_batch_readonly_txns = 0;
    engine.arrival_checkpoint_txns = 0;
    engine.deliver_arrivals(Some("StormItem")).await;
    assert_eq!(
        engine.arrival_batch_readonly_txns, 1,
        "page admission check must run in a single batched readonly txn"
    );
    assert_eq!(
        engine.arrival_checkpoint_txns, 0,
        "hidden slot ahead on the page must suppress doomed checkpoint writes"
    );

    // Claim all 5 materialized invocations.
    for doc_id in &matching_doc_ids {
        let key =
            gents_protocol::trigger_delivery::idempotency_key(binding_id, "StormItem", doc_id);
        let rows = agent_access
            .execute(&format!(
                r#"{{ CallbackInvocation(filter: {{ idempotency_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&key),
            ))
            .await
            .unwrap();
        let inv_doc_id = rows["data"]["CallbackInvocation"][0]["_docID"]
            .as_str()
            .expect("matching doc must materialize")
            .to_owned();
        agent_access
            .write(
                "test.storm.claim",
                &format!(
                    r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "claimed", claimed_at: "2026-01-01T00:00:00Z", claimed_callback: "{{}}" }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(&inv_doc_id),
                ),
            )
            .await
            .unwrap();
    }

    // One pass observes the 5 claims in a single batched readonly txn and caches them in settled_cursors.
    engine.arrival_batch_readonly_txns = 0;
    engine.arrival_checkpoint_txns = 0;
    engine.deliver_arrivals(Some("StormItem")).await;
    assert_eq!(engine.arrival_batch_readonly_txns, 1);
    assert_eq!(engine.arrival_checkpoint_txns, 0);

    // Subsequent rescans (even after periodic reconcile_bindings!) must open ZERO
    // readonly arrival-admission txns and ZERO doomed checkpoint write txns!
    engine.arrival_batch_readonly_txns = 0;
    engine.arrival_checkpoint_txns = 0;
    for _ in 0..3 {
        engine.reconcile_bindings().await;
        engine.deliver_arrivals(Some("StormItem")).await;
    }
    assert_eq!(
        engine.arrival_batch_readonly_txns, 0,
        "settled cursors must be skipped with zero DB transactions across rescans"
    );
    assert_eq!(
        engine.arrival_checkpoint_txns, 0,
        "hidden slot must continue suppressing doomed checkpoint writes across rescans"
    );

    // Granting slot 1 later still delivers slot 1 immediately and advances the durable cursor!
    writer_access
        .transact_write("test.storm.grant_hidden", |txn| {
            let hidden_doc_id = &hidden_doc_id;
            let agent_did_parsed = &agent_did_parsed;
            Box::pin(async move {
                txn.add_actor_relationship("StormItem", hidden_doc_id, "reader", agent_did_parsed)
                    .await
            })
        })
        .await
        .unwrap();
    engine.deliver_arrivals(Some("StormItem")).await;
    let hidden_key =
        gents_protocol::trigger_delivery::idempotency_key(binding_id, "StormItem", &hidden_doc_id);
    let hidden_rows = agent_access
        .execute(&format!(
            r#"{{ CallbackInvocation(filter: {{ idempotency_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&hidden_key),
        ))
        .await
        .unwrap();
    let hidden_inv_doc = hidden_rows["data"]["CallbackInvocation"][0]["_docID"]
        .as_str()
        .expect("grant-after-observation on slot 1 must deliver immediately")
        .to_owned();
    agent_access
        .write(
            "test.storm.claim_hidden",
            &format!(
                r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "claimed", claimed_at: "2026-01-01T00:00:00Z", claimed_callback: "{{}}" }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&hidden_inv_doc),
            ),
        )
        .await
        .unwrap();
    engine.deliver_arrivals(Some("StormItem")).await;

    let consumer = EventConsumer::CallbackBinding {
        binding_id: binding_id.to_owned(),
    };
    let final_after = agent_access
        .transact_readonly("test.storm.final_cursor", |txn| {
            let owner = &owner;
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::load_for_source(
                    txn,
                    owner,
                    consumer,
                    "StormItem",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap()
        .cursor
        .after;
    assert_eq!(
        final_after, "11",
        "durable cursor must advance past all 11 arrivals once slot 1 is granted and claimed"
    );

    node.shutdown().await.expect("node shutdown");
}

/// The fixture Agent's own access and document, beside a User who administers
/// its Node and whose rows the Agent may read.
struct SharedAgent {
    db: gents_store::test_support::TestStore,
    access: gents_store::config_client::ConfigAccess,
    agent: String,
    parent: String,
    user_access: gents_store::config_client::ConfigAccess,
}

impl SharedAgent {
    async fn start(name: &str) -> Self {
        use gents_store::identity::{KeyIdentity, NodeIdentity};
        let keys = tempfile::tempdir().unwrap();
        let user = KeyIdentity::load_or_create(keys.path().join("user.key"), None).unwrap();
        let db = test_node(name).await;
        let owner = db.node_identity.did();
        super::seed_test_agent(&db.node, owner).await;
        super::grant_test_node_administrator(&db.node, user.did()).await;
        let node_access = gents_store::config_client::ConfigAccess::local_as(
            db.node.clone(),
            identity::Did::new(owner).unwrap(),
        );
        gents_store::identity::GrantSet::OperatorUser
            .grant(&node_access, &user.did().parse().unwrap())
            .await
            .unwrap();
        let access = fixture_agent_access(&db.node, FIXTURE_AGENT_NONCE);
        let agent = fixture_agent_did(FIXTURE_AGENT_NONCE);
        let parent = access.execute("{ Agent { _docID } }").await.unwrap()["data"]["Agent"][0]
            ["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        node_access
            .add_actor_relationship("Agent", &parent, "reader", &agent.parse().unwrap())
            .await
            .unwrap();
        let user_access = db.client_access(&user);
        Self {
            db,
            access,
            agent,
            parent,
            user_access,
        }
    }

    /// Files `inputs` under the Agent as the User.
    async fn file_as_user(&self, inputs: &[serde_json::Value]) -> Vec<String> {
        self.user_access
            .transact_write("test.file_foreign_invocation", |txn| {
                Box::pin(async move {
                    let mut filed = Vec::with_capacity(inputs.len());
                    for input in inputs {
                        let created = txn
                            .execute_client_signed_create(
                                "mutation($input: CallbackInvocationMutationInputArg!) { create_CallbackInvocation(input: $input) { _docID } }",
                                &json!({"input": input}),
                                gents_protocol::schemas::CALLBACK_INVOCATION,
                            )
                            .await?;
                        filed.push(gents_store::graphql::created_doc_id(
                            &created,
                            "CallbackInvocation",
                        )?);
                    }
                    Ok::<_, anyhow::Error>(filed)
                })
            })
            .await
            .unwrap()
    }
}

/// Rows another author filed under the Agent, more than a page of them, do not
/// keep the Agent's own row from being found, and the read stops at the page
/// that holds as many own rows as asked for.
#[nuclei::test]
async fn a_bounded_read_passes_other_authors_rows_and_stops_at_its_limit() {
    use gents_store::config_client::{count_statements, OwnedRowsQuery};

    let shared = SharedAgent::start("callback-owned-pages").await;
    let owner = shared.db.node_identity.did();
    for id in ["own-1", "own-2", "own-3"] {
        super::create_pending_invocation(
            &shared.db.node,
            &shared.access,
            &sample_invocation(id, owner, id),
        )
        .await
        .unwrap();
    }
    let read = async |limit: usize| {
        let (rows, counts) =
            count_statements(shared.access.transact_readonly("test.owned_rows", |txn| {
                Box::pin(async move {
                    let query = OwnedRowsQuery {
                        collection: "CallbackInvocation",
                        filter: "attempts: { _eq: 0 }",
                        order: "invocation_id: DESC",
                        fields: "invocation_id",
                    };
                    Ok::<_, anyhow::Error>(txn.first_owned_rows(query, limit).await?)
                })
            }))
            .await;
        let rows = rows.unwrap();
        let ids = |rows: &[serde_json::Value]| {
            rows.iter()
                .map(|row| row["invocation_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let pages = counts
            .statements()
            .filter(|(_, statement)| statement.contains("CallbackInvocation("))
            .count();
        (ids(&rows.own), rows.passed.len(), pages)
    };
    assert_eq!(
        read(2).await,
        (vec!["own-3".to_owned(), "own-2".to_owned()], 0, 1)
    );

    let others: Vec<_> = (0..70)
        .map(|index| {
            let id = format!("z-other-{index:02}");
            json!({
                "invocation_id": id, "owner_node_did": owner, "agent_did": shared.agent,
                "_agentID": shared.parent, "idempotency_key": id, "attempts": 0,
                "lifecycle_state": LIFECYCLE_RUNNING, "created_at": "2999-01-01T00:00:00Z",
            })
        })
        .collect();
    shared.file_as_user(&others).await;
    assert_eq!(
        read(2).await,
        (vec!["own-3".to_owned(), "own-2".to_owned()], 70, 3)
    );
    let all: Vec<_> = ["own-3", "own-2", "own-1"].map(str::to_owned).into();
    assert_eq!(read(100).await, (all, 70, 1));
    shared.db.node.shutdown().await.expect("node shutdown");
}

/// The recovery sweep acts as the Agent on every invocation it lists, so an
/// invocation another actor filed in the Agent's name is not listed or
/// decoded, and does not hold back the Agent's own.
#[nuclei::test]
async fn recovery_performs_only_invocations_the_agent_filed() {
    let shared = SharedAgent::start("callback-foreign-invocation").await;
    let node = shared.db.node.clone();
    let owner = shared.db.node_identity.did();
    let (access, agent, parent) = (&shared.access, &shared.agent, &shared.parent);
    let decodable = |id: &str, state: &str| {
        json!({
            "invocation_id": id, "owner_node_did": owner, "agent_did": agent,
            "_agentID": parent, "callback_id": "cb-1",
            "origin": sample_invocation(id, owner, id).origin, "input": {},
            "idempotency_key": format!("foreign:{id}"), "lifecycle_state": state,
            "created_at": "2999-01-01T00:00:00Z",
        })
    };
    let undecodable = json!({
        "invocation_id": "foreign-undecodable", "owner_node_did": owner, "agent_did": agent,
        "_agentID": parent, "idempotency_key": "foreign:undecodable",
        "lifecycle_state": LIFECYCLE_RUNNING, "created_at": "2999-01-01T00:00:00Z",
    });
    let foreign_docs = shared
        .file_as_user(&[
            decodable("foreign-claimed", super::LIFECYCLE_CLAIMED),
            decodable("foreign-running", LIFECYCLE_RUNNING),
            decodable("foreign-succeeded", LIFECYCLE_SUCCEEDED),
            decodable("foreign-failed", LIFECYCLE_FAILED),
            undecodable,
        ])
        .await;
    let own = sample_invocation("own", owner, "src-doc-1");
    super::create_pending_invocation(&node, access, &own)
        .await
        .unwrap();
    let seen = access
        .execute("{ CallbackInvocation { _docID } }")
        .await
        .unwrap();
    assert_eq!(
        seen["data"]["CallbackInvocation"].as_array().unwrap().len(),
        6
    );

    let mut engine = super::CallbackEngine::new(
        node.clone(),
        owner.to_owned(),
        None,
        nuclei::sync::CancellationToken::new(),
    );
    engine.snapshots = Some(super::test_snapshot());
    let listed = super::documents::list_recoverable_invocations(&node, owner, &engine)
        .await
        .unwrap();
    let listed: Vec<_> = listed
        .iter()
        .map(|row| row.invocation_id.as_str())
        .collect();
    assert_eq!(listed, ["own"]);
    assert!(super::documents::list_recent_failed(&node, owner, &engine)
        .await
        .unwrap()
        .is_empty());
    assert!(
        super::documents::load_invocations_by_doc_ids(&node, owner, agent, &foreign_docs)
            .await
            .unwrap()
            .is_empty()
    );
    for id in ["foreign-claimed", "foreign-undecodable"] {
        assert!(super::documents::load_invocation(&node, id, owner, agent)
            .await
            .unwrap()
            .is_none());
    }
    node.shutdown().await.expect("node shutdown");
}

/// A key that files rows of its own on `db`'s Node, with a client for it.
async fn row_author(
    db: &gents_store::test_support::TestStore,
    keys: &TempDir,
    name: &str,
) -> (identity::Did, gents_store::config_client::ConfigAccess) {
    use gents_store::identity::{KeyIdentity, NodeIdentity};
    let key = KeyIdentity::load_or_create(keys.path().join(name), None).unwrap();
    let did = identity::Did::new(key.did()).unwrap();
    gents_store::identity::GrantSet::OperatorUser
        .grant(
            &gents_store::config_client::ConfigAccess::local_as(
                db.node.clone(),
                identity::Did::new(db.node_identity.did()).unwrap(),
            ),
            &did,
        )
        .await
        .unwrap();
    (did, db.client_access(&key))
}

async fn file_agent_child(
    access: &gents_store::config_client::ConfigAccess,
    collection: &str,
    input: serde_json::Value,
) -> anyhow::Result<String> {
    use gents_protocol::schemas;
    let schema = match collection {
        "Agent" => schemas::AGENT,
        "CallbackInvocation" => schemas::CALLBACK_INVOCATION,
        "CallbackResult" => schemas::CALLBACK_RESULT,
        "EventGroupState" => schemas::EVENT_GROUP_STATE,
        "ExternalImportCursor" => schemas::EXTERNAL_IMPORT_CURSOR,
        other => panic!("{other} is no Agent child"),
    };
    access
        .transact_write("test.agent_child", |txn| {
            let variables = json!({ "input": input });
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                        &variables,
                        schema,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&created, collection)?)
            })
        })
        .await
}

#[nuclei::test]
async fn agent_children_are_filed_by_the_agent_and_its_administrators() {
    let keys = tempfile::tempdir().unwrap();
    let db = test_node("callback-child-gate").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    let worker = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let parent = worker.execute("{ Agent { _docID } }").await.unwrap()["data"]["Agent"][0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let runtime = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(owner).unwrap(),
    );
    let mut authors = vec![("worker", worker)];
    for name in ["user", "writer", "reader", "other"] {
        let (did, access) = row_author(&db, &keys, name).await;
        match name {
            "user" => super::grant_test_node_administrator(&node, did.as_str()).await,
            "other" => {}
            relation => {
                let relation = if relation == "writer" {
                    "session_writer"
                } else {
                    relation
                };
                runtime
                    .add_actor_relationship("Agent", &parent, relation, &did)
                    .await
                    .unwrap();
            }
        }
        authors.push((name, access));
    }
    for case in gents_lean_vocab::families::agent_child_access_creation::cases() {
        let (actor, collection) = (case.input.actor.as_str(), case.input.collection.as_str());
        let access = authors
            .iter()
            .find_map(|(name, access)| (*name == actor).then_some(access))
            .expect("modeled author");
        let input = match collection {
            "CallbackInvocation" => json!({
                "_agentID": parent, "owner_node_did": owner, "invocation_id": actor,
                "idempotency_key": actor,
            }),
            "CallbackResult" => json!({
                "_agentID": parent, "owner_node_did": owner, "result_id": actor,
                "invocation_id": actor,
            }),
            "EventGroupState" => json!({
                "_agentID": parent, "node_did": owner, "group_key": actor,
            }),
            "ExternalImportCursor" => json!({
                "_agentID": parent, "node_did": owner, "agent_did": fixture_agent_did(FIXTURE_AGENT_NONCE),
                "cursor_key": actor, "source": "claude_code", "source_path": actor, "imported_at": "2026-01-01T00:00:00Z",
            }),
            other => panic!("unknown modeled collection {other}"),
        };
        case.check(file_agent_child(access, collection, input).await.is_ok());
    }
    let user_access = authors
        .iter()
        .find_map(|(name, access)| (*name == "user").then_some(access))
        .expect("modeled user");
    let shared_cursor = file_agent_child(
        user_access,
        "ExternalImportCursor",
        json!({
            "_agentID": parent,
            "node_did": owner,
            "agent_did": fixture_agent_did(FIXTURE_AGENT_NONCE),
            "cursor_key": "shared-access-cursor",
            "source": "claude_code",
            "source_path": "shared-access",
            "imported_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await
    .unwrap();
    user_access
        .add_resource_relationship(
            "ExternalImportCursor",
            &shared_cursor,
            "parent",
            "agents",
            &parent,
        )
        .await
        .unwrap();
    for case in gents_lean_vocab::families::agent_child_access_shared_access::cases() {
        let access = authors
            .iter()
            .find_map(|(name, access)| (*name == case.input.actor.as_str()).then_some(access))
            .expect("modeled author");
        let allowed = match case.input.permission.as_str() {
            "read" => {
                let query = format!(
                    r#"{{ ExternalImportCursor(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(&shared_cursor)
                );
                !access.execute(&query).await.unwrap()["data"]["ExternalImportCursor"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            }
            "update" => access
                .transact_write("test.agent_child.shared_update", |txn| {
                    let shared_cursor = &shared_cursor;
                    Box::pin(async move {
                        let mutation = format!(
                            r#"mutation($input: ExternalImportCursorMutationInputArg!) {{ update_ExternalImportCursor(filter: {{ _docID: {{ _eq: "{}" }} }}, input: $input) {{ _docID }} }}"#,
                            gents_store::graphql::escape_graphql_string(shared_cursor)
                        );
                        let updated = txn
                            .execute_client_signed_update(
                                &mutation,
                                &json!({ "input": { "imported_at": "2026-01-02T00:00:00Z" } }),
                                gents_protocol::schemas::EXTERNAL_IMPORT_CURSOR,
                            )
                            .await?;
                        Ok::<_, anyhow::Error>(
                            !updated["data"]["update_ExternalImportCursor"]
                                .as_array()
                                .unwrap()
                                .is_empty(),
                        )
                    })
                })
                .await
                .unwrap_or(false),
            other => panic!("unknown modeled operation {other}"),
        };
        case.check(allowed);
    }
    node.shutdown().await.expect("node shutdown");
}

/// An Agent's arrivals and groups are those it recorded. Rows with the same
/// keys that another author filed under an Agent of its own are not among them.
#[nuclei::test]
async fn another_authors_rows_neither_answer_for_nor_take_an_agents_keys() {
    use crate::triggers::engine::event_delivery::{
        load_or_create_group, quiesce_group, quiesced_groups, Delivery,
    };

    let keys = tempfile::tempdir().unwrap();
    let db = test_node("callback-foreign-keys").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let agent = identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap();
    let (author, author_access) = row_author(&db, &keys, "author").await;
    let foreign = file_agent_child(
        &author_access,
        "Agent",
        json!({
            "node_did": owner, "agent_did": author.as_str(), "creation_nonce": "foreign",
            "inference_profile_id": "fixture-profile", "enabled": true,
        }),
    )
    .await
    .unwrap();
    author_access
        .add_actor_relationship("Agent", &foreign, "reader", &agent)
        .await
        .unwrap();

    let binding = CallbackBindingDoc {
        node_did: owner.to_owned(),
        ..binding()
    };
    let source: gents_documents::EventSource = serde_json::from_value(json!({
        "node_did": owner, "event_source_id": "events", "source_collection": "WorkUnit",
        "correlation_field": "batch", "group": {"timeout_secs": 1},
    }))
    .unwrap();
    let delivery = Delivery::Callback {
        binding: &binding,
        source: &source,
    };
    let group_key = delivery.group_key("batch");
    let key = gents_protocol::trigger_delivery::idempotency_key("bind-1", "WorkUnit", "unit");
    for (collection, input) in [
        (
            "CallbackInvocation",
            json!({
                "_agentID": foreign, "owner_node_did": owner, "agent_did": agent.as_str(),
                "invocation_id": "own", "idempotency_key": key,
                "origin": "no origin", "claimed_at": "2026-01-01T00:00:00Z",
                "claimed_callback": "claimed", "lifecycle_state": LIFECYCLE_SUCCEEDED,
            }),
        ),
        (
            "CallbackResult",
            json!({
                "_agentID": foreign, "owner_node_did": owner, "agent_did": agent.as_str(),
                "result_id": "own-result", "invocation_id": "own",
            }),
        ),
        (
            "EventGroupState",
            json!({
                "_agentID": foreign, "node_did": owner, "group_key": group_key,
                "quiesced_at": "2026-01-01T00:00:00Z",
            }),
        ),
    ] {
        file_agent_child(&author_access, collection, input)
            .await
            .unwrap();
        let seen = access
            .execute(&format!("{{ {collection} {{ _docID }} }}"))
            .await
            .unwrap();
        assert_eq!(seen["data"][collection].as_array().unwrap().len(), 1);
    }

    let consumer = gents_protocol::event_delivery::EventConsumer::CallbackBinding {
        binding_id: "bind-1".into(),
    };
    let arrival = || {
        access.transact_readonly("test.arrival", |txn| {
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::arrival_admitted(
                    txn, owner, consumer, "WorkUnit", "unit",
                )
                .await
            })
        })
    };
    assert!(!arrival().await.unwrap());
    let mut own = CallbackInvocationDoc {
        idempotency_key: key,
        ..sample_invocation("own", owner, "unit")
    };
    super::create_pending_invocation(&node, &access, &own)
        .await
        .unwrap();
    own.lifecycle_state = LIFECYCLE_RUNNING.into();
    own.claimed_at = Some("2026-01-01T00:00:00Z".into());
    own.claimed_callback = Some("claimed".into());
    assert!(
        super::update_invocation(&access, &own, Some(LIFECYCLE_PENDING))
            .await
            .unwrap()
    );
    assert!(arrival().await.unwrap());
    super::documents::create_callback_result(
        &node,
        &access,
        &sample_result("own-result", "own", owner),
    )
    .await
    .unwrap();

    let keys = [group_key.as_str()];
    let groups = || quiesced_groups(&access, delivery, &keys);
    assert!(groups().await.unwrap().is_empty());
    let group = load_or_create_group(&access, delivery, "batch")
        .await
        .unwrap();
    assert_eq!(group.state.quiesced_at, None);
    quiesce_group(&access, &group, "done").await.unwrap();
    assert!(groups().await.unwrap().contains(&group_key));
    node.shutdown().await.expect("node shutdown");
}

/// Only a Node record this Node or its administrator wrote makes its DID an
/// installer.
#[nuclei::test]
async fn a_self_published_node_is_no_trusted_callback_signer() {
    use gents_store::identity::{KeyIdentity, NodeIdentity};

    let keys = tempfile::tempdir().unwrap();
    let unrelated = KeyIdentity::load_or_create(keys.path().join("unrelated.key"), None).unwrap();
    let db = test_node("callback-self-published-node").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    super::seed_test_agent(&node, owner).await;
    let node_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(owner).unwrap(),
    );
    gents_store::identity::GrantSet::AgentBaseline
        .grant(&node_access, &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let unrelated_access = db.client_access(&unrelated);
    unrelated_access
        .transact_write("test.self_published_node", |txn| {
            let did = unrelated.did();
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                        &json!({"input": {"node_did": did, "enabled": true}}),
                        gents_protocol::schemas::NODE,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "Node")?;
                txn.add_actor_relationship("Node", &doc, "runtime_reader", &owner.parse()?)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let seen = node_access.execute("{ Node { _docID } }").await.unwrap();
    assert_eq!(seen["data"]["Node"].as_array().unwrap().len(), 2);

    let trusted = super::documents::load_trusted_callback_signers(&node, owner)
        .await
        .unwrap();
    assert_eq!(trusted, BTreeSet::from([owner.to_owned()]));
    node.shutdown().await.expect("node shutdown");
}
