use super::command::contracts::help_patch_contracts;
use super::*;
use crate::builtin::self_config::agent::{admit_sibling_tools_target, SiblingToolsTarget};
use crate::builtin::self_config::agent::{
    decide_agent_operation, materialize_agent, AgentActor, AgentCandidate, AgentCatalogView,
    AgentCreateRequest, AgentOperation,
};
use crate::builtin::self_config::{apply_tool_grant_selection, validate_tool_network_selection};
use crate::builtin::self_config::{
    guard_agent_keeps_reach, guard_tools_keep_control, guard_tools_keep_grants,
    reselection_keeps_grants, OperatorGrants,
};
use crate::native::CommandNetworkMode;
use gents_documents::patch::{apply_patch, ensure_admissible, SelfConfigPatch, SelfConfigTarget};
use gents_lean_vocab::families::contracts_self_config_case::{
    BackendWire, FieldValueWire, SelfConfigCaseInput, SelfConfigCaseOutput,
};
use gents_protocol::operations::inference::InferenceActor;
use gents_protocol::tool_names::{CONFIG_TOOL_NAME, SELF_CONFIG_TOOL_NAMES};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

fn doc_map(entries: &[FieldValueWire]) -> Map<String, Value> {
    entries
        .iter()
        .map(|entry| (entry.field.clone(), Value::String(entry.value.clone())))
        .collect()
}

fn entry_value(action: &str, value: Option<&String>) -> Option<Value> {
    match action {
        "set" => Some(Value::String(
            value.expect("set patch entry must carry a value").clone(),
        )),
        "clear" => None,
        other => panic!("unknown patch action {other}"),
    }
}

fn case_patch(case: &SelfConfigCaseInput) -> SelfConfigPatch {
    case.patch
        .iter()
        .map(|entry| {
            (
                entry.field.clone(),
                entry_value(&entry.action, entry.value.as_ref()),
            )
        })
        .collect()
}

fn case_guards(
    target: SelfConfigTarget,
    case: &SelfConfigCaseInput,
    patch: &SelfConfigPatch,
) -> anyhow::Result<()> {
    let held = OperatorGrants {
        pack_install: case.held_grants.pack_install,
        policy: case.held_grants.policy,
        pack_authority: case.held_grants.pack_authority,
        ..Default::default()
    };
    let typed = || typed_merge(target, case, patch);
    let grants = match target {
        SelfConfigTarget::Tools => {
            let (stored, candidate) = typed();
            guard_tools_keep_grants(&held, Some(&stored), &candidate)
        }
        SelfConfigTarget::AgentContext | SelfConfigTarget::Agent => {
            let selected = |doc: &Option<Vec<FieldValueWire>>| {
                doc.as_deref()
                    .map(|doc| typed_doc(SelfConfigTarget::Tools, doc))
            };
            reselection_keeps_grants(
                &held,
                selected(&case.selected_before).as_ref(),
                selected(&case.selected_after).as_ref(),
            )
        }
        _ => Ok(()),
    };
    let guard = if case.guarded {
        let (stored, candidate) = typed();
        match target {
            SelfConfigTarget::Tools => guard_tools_keep_control(&stored, &candidate),
            SelfConfigTarget::Agent => guard_agent_keeps_reach(&stored, &candidate),
            SelfConfigTarget::InferenceBackend => {
                let auth = |doc: &Map<String, Value>| {
                    serde_json::from_value::<gents_documents::BackendAuth>(
                        doc.get("auth").cloned().unwrap_or(Value::Null),
                    )
                };
                match (auth(&stored), auth(&candidate)) {
                    (Ok(stored), Ok(candidate)) => {
                        gents_inference::operations::backend_update_decision(
                            InferenceActor::Agent,
                            &stored,
                            &candidate,
                        )
                        .admit()
                        .map_err(anyhow::Error::from)
                    }
                    _ => Err(anyhow::anyhow!("{}: backend auth is not valid", case.name)),
                }
            }
            SelfConfigTarget::InferenceProfile => {
                let backend = |doc: &Map<String, Value>| {
                    let id = doc.get("backend_id")?;
                    case.backends
                        .iter()
                        .find(|backend| &parse_nested(backend.backend_id.clone().into()) == id)
                        .map(typed_backend)
                };
                match backend(&candidate) {
                    Some(next) => gents_inference::operations::profile_choice_decision(
                        InferenceActor::Agent,
                        backend(&stored).as_ref(),
                        &next,
                        None,
                    )
                    .admit(&next.backend_id, &next.provider_kind.to_string())
                    .map_err(anyhow::Error::from),
                    None => Err(anyhow::anyhow!("{}: unknown next backend", case.name)),
                }
            }
            other => panic!("{}: no runtime guard for {other:?}", case.name),
        }
    } else {
        Ok(())
    };
    grants.and(guard)
}

fn projected(target: SelfConfigTarget, doc: &Map<String, Value>) -> Vec<FieldValueWire> {
    let value = |field: &str, value: &Value| FieldValueWire {
        field: field.to_owned(),
        value: value
            .as_str()
            .unwrap_or_else(|| panic!("{field}: merged value is not text: {value}"))
            .to_owned(),
    };
    target
        .all_fields()
        .iter()
        .filter_map(|field| doc.get(*field).map(|v| value(field, v)))
        .chain(
            doc.iter()
                .filter(|(field, _)| !target.all_fields().contains(&field.as_str()))
                .map(|(field, v)| value(field, v)),
        )
        .collect()
}

#[test]
fn contracts_self_config_case_matches_lean() {
    for case in gents_lean_vocab::families::contracts_self_config_case::cases() {
        let input = &case.input;
        let observed = SelfConfigTarget::from_collection_name(&input.collection).map(|target| {
            let stored = doc_map(&input.doc);
            let patch = case_patch(input);
            let admissible = ensure_admissible(target, &patch).is_ok();
            let accepted =
                admissible && input.validates && case_guards(target, input, &patch).is_ok();
            let result = if accepted {
                apply_patch(target, &stored, &patch)
            } else {
                stored
            };
            SelfConfigCaseOutput {
                admissible,
                accepted,
                result: projected(target, &result),
            }
        });
        case.check(observed);
    }
}

fn typed_backend(backend: &BackendWire) -> gents_documents::InferenceBackend {
    let id = parse_nested(backend.backend_id.clone().into());
    serde_json::from_value(serde_json::json!({
        "node_did": "did:key:node-a",
        "backend_id": id,
        "name": id,
        "provider_kind": backend.provider_kind,
        "endpoint": "http://127.0.0.1:1/v1",
        "auth": parse_nested(Value::String(backend.auth.clone())),
    }))
    .unwrap_or_else(|error| panic!("{}: {error}", backend.backend_id))
}

fn parse_nested(value: Value) -> Value {
    let text = value.as_str().expect("Lean group value is text");
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

fn typed_merge(
    target: SelfConfigTarget,
    case: &SelfConfigCaseInput,
    patch: &SelfConfigPatch,
) -> (Map<String, Value>, Map<String, Value>) {
    let stored = typed_doc(target, &case.doc);
    let patch: SelfConfigPatch = patch
        .iter()
        .map(|(field, value)| (field.clone(), value.clone().map(parse_nested)))
        .collect();
    let candidate = apply_patch(target, &stored, &patch);
    (stored, candidate)
}

fn typed_doc(target: SelfConfigTarget, entries: &[FieldValueWire]) -> Map<String, Value> {
    let mut doc: Map<String, Value> = entries
        .iter()
        .map(|entry| {
            let value = Value::String(entry.value.clone());
            let value = if entry.field == target.unique_field() || entry.field == "node_did" {
                value
            } else {
                parse_nested(value)
            };
            (entry.field.clone(), value)
        })
        .collect();
    doc.entry(target.unique_field())
        .or_insert_with(|| Value::String("doc-1".into()));
    doc.insert("node_did".into(), Value::String("did:key:node-a".into()));
    doc
}

type AgentDecisionInputs =
    gents_lean_vocab::families::contracts_self_config_agent_decision::AgentDecisionInput<
        String,
        String,
    >;

fn agent_catalog(inputs: &AgentDecisionInputs) -> AgentCatalogView {
    AgentCatalogView {
        agents: inputs
            .agents
            .iter()
            .map(|agent| (agent.agent_did.clone(), agent.enabled))
            .collect(),
        default_id: inputs.default_id.clone(),
        published_profiles: inputs.published_profiles.iter().cloned().collect(),
    }
}

fn agent_actor(inputs: &AgentDecisionInputs) -> AgentActor {
    AgentActor {
        did: inputs.actor.did.clone(),
        catalog: inputs.actor.catalog,
        configures: inputs.actor.configures.iter().cloned().collect(),
    }
}

fn agent_operation(inputs: &AgentDecisionInputs) -> AgentOperation {
    match inputs.operation.as_str() {
        "create" => {
            let input = inputs
                .create_input
                .as_ref()
                .unwrap_or_else(|| panic!("{}: create without create_input", inputs.name));
            AgentOperation::Create(AgentCreateRequest {
                display_name: input.display_name.clone(),
                system_prompt: input.system_prompt.clone(),
                inference_profile_id: input.inference_profile_id.clone(),
                clone_from: Some(input.clone_from.clone()).filter(|source| !source.is_empty()),
                context_id: input.context_id.clone(),
            })
        }
        "edit" => AgentOperation::Edit(
            inputs
                .edit_patch
                .as_ref()
                .unwrap_or_else(|| panic!("{}: edit without edit_patch", inputs.name))
                .iter()
                .map(|entry| {
                    (
                        entry.field.clone(),
                        entry_value(&entry.action, entry.value.as_ref()),
                    )
                })
                .map(|(field, value)| match field.as_str() {
                    "enabled" | "tags" => {
                        let value = value.map(parse_nested);
                        (field, value)
                    }
                    _ => (field, value),
                })
                .collect(),
        ),
        "disable" => AgentOperation::Disable,
        other => panic!("{}: unknown agent operation {other}", inputs.name),
    }
}

#[test]
fn generated_agent_decision_cases_drive_production_agent_admission() {
    gents_lean_vocab::families::contracts_self_config_agent_decision::replay::<
        String,
        String,
        String,
    >(|inputs| {
        let decision = decide_agent_operation(
            &agent_catalog(inputs),
            &agent_actor(inputs),
            &agent_operation(inputs),
            &inputs.target,
            inputs.make_default,
        );
        gents_lean_vocab::families::contracts_self_config_agent_decision::AgentDecisionOutput {
            accepted: decision.is_ok(),
            refusal: decision.as_ref().err().map(|error| {
                error
                    .refusal()
                    .unwrap_or_else(|| {
                        panic!(
                            "{}: refused without an agent refusal: {error:?}",
                            inputs.name
                        )
                    })
                    .as_str()
                    .to_string()
            }),
        }
    });
}

fn decode_candidate(
    candidate: &gents_lean_vocab::families::contracts_self_config_agent_materialization::CandidateWire<String>,
) -> AgentCandidate {
    let node_did = &candidate.node_did;
    AgentCandidate {
        agents: candidate
            .agents
            .iter()
            .map(|agent| {
                serde_json::from_value(serde_json::json!({
                    "agent_did": agent.agent_did,
                    "creation_nonce": agent.creation_nonce,
                    "node_did": node_did,
                    "context_id": agent.context_id,
                    "inference_profile_id": agent.inference_profile_id,
                    "enabled": agent.enabled,
                }))
                .unwrap_or_else(|error| panic!("{}: Agent: {error}", agent.agent_did))
            })
            .collect(),
        contexts: candidate
            .contexts
            .iter()
            .map(|context| {
                assert!(
                    context.tool_names.is_empty(),
                    "{}: AgentContext has no tool-name field; select Tools by tools_id",
                    context.context_id
                );
                serde_json::from_value(serde_json::json!({
                    "context_id": context.context_id,
                    "node_did": node_did,
                    "system_prompt": context.system_prompt,
                    "skill_ids": context.skill_ids,
                }))
                .unwrap_or_else(|error| panic!("{}: AgentContext: {error}", context.context_id))
            })
            .collect(),
        inference_profiles: candidate
            .inference_profiles
            .iter()
            .map(|profile| {
                serde_json::from_value(serde_json::json!({
                    "profile_id": profile.profile_id,
                    "node_did": node_did,
                    "backend_id": profile.backend_id,
                    "model_name": profile.model_name,
                    "reasoning_effort": profile.reasoning_effort,
                }))
                .unwrap_or_else(|error| panic!("{}: InferenceProfile: {error}", profile.profile_id))
            })
            .collect(),
        inference_backends: candidate
            .inference_backends
            .iter()
            .map(|backend| {
                serde_json::from_value(serde_json::json!({
                    "backend_id": backend.backend_id,
                    "node_did": node_did,
                    "name": backend.backend_id,
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:1/v1",
                    "auth": {"kind": "unauthenticated"},
                    "enabled": backend.enabled,
                }))
                .unwrap_or_else(|error| panic!("{}: InferenceBackend: {error}", backend.backend_id))
            })
            .collect(),
    }
}

#[test]
fn generated_agent_materialization_cases_drive_production_agent_materialization() {
    use gents_lean_vocab::families::contracts_self_config_agent_materialization as materialization;
    gents_lean_vocab::families::contracts_self_config_agent_materialization::replay::<
        String,
        String,
        String,
    >(|case| {
        let mut decision = serde_json::to_value(case).expect("case encodes");
        decision
            .as_object_mut()
            .expect("case is an object")
            .remove("candidate");
        let inputs: AgentDecisionInputs =
            serde_json::from_value(decision).expect("decision inputs decode");
        let candidate = decode_candidate(&case.candidate);
        materialize_agent(
            &agent_catalog(&inputs),
            &agent_actor(&inputs),
            &agent_operation(&inputs),
            &inputs.target,
            inputs.make_default,
            &candidate,
            &case.candidate.node_did,
        )
        .map(|actual| materialization::SessionWire {
            instructions: actual.instructions,
            skill_ids: actual.skill_ids,
            tool_names: actual.tool_names,
            backend_id: actual.backend_id,
            model: actual.model,
            effort: actual.effort.map(|effort| {
                serde_json::to_value(effort)
                    .expect("effort serializes")
                    .as_str()
                    .expect("effort is a string")
                    .to_string()
            }),
        })
    });
}

#[test]
fn generated_agent_resolution_cases_drive_the_agent_commit_check() {
    gents_lean_vocab::families::contracts_self_config_agent_resolution::replay::<
        super::agent::CandidateResolution,
        String,
    >(|case| {
        let candidate = decode_candidate(
            &serde_json::from_value(serde_json::to_value(&case.candidate).expect("encodes"))
                .expect("the resolution family's candidate is the materialization's"),
        );
        super::agent::candidate_resolution(
            &candidate,
            &case.candidate.node_did,
            &case.target,
            case.enabled,
        )
    });
}

#[test]
fn generated_sibling_tools_cases_drive_production_tools_selection() {
    gents_lean_vocab::families::contracts_self_config_sibling_tools::replay::<CommandNetworkMode>(
        |case| {
            let admitted = admit_sibling_tools_target(&SiblingToolsTarget {
                owner_matches: case.owner_matches,
                shared_context: case.shared_context,
                shared_tools: case.shared_tools,
            })
            .is_ok()
                && validate_tool_network_selection(case.requested_network).is_ok();
            let mut tools = gents_documents::Tools::default();
            apply_tool_grant_selection(&mut tools, None, Some(case.existing_network));
            apply_tool_grant_selection(&mut tools, None, case.requested_network);
            let selected = tools
                .host
                .as_ref()
                .and_then(|host| host.bash.as_ref())
                .and_then(|bash| bash.network_mode)
                .expect("existing network mode is materialized");
            if admitted {
                assert!(
                    selected.meet(case.existing_network) == selected,
                    "{case:?}: selection widened"
                );
            }
            gents_lean_vocab::families::contracts_self_config_sibling_tools::SiblingToolsOutput {
                admitted,
                result_network: selected,
            }
        },
    );
}

#[test]
fn generated_self_config_selection_cases_drive_production_tools_selection() {
    gents_lean_vocab::families::contracts_self_config_tool_flag::replay(|case| {
        let mut tools = gents_documents::Tools::default();
        apply_tool_grant_selection(&mut tools, Some(case.existing), None);
        apply_tool_grant_selection(&mut tools, case.requested, None);
        assert!(tools.self_config.is_none());
        tools
            .integrations
            .as_ref()
            .and_then(|v| v.lsp.as_ref())
            .is_some()
    });
}

fn job_guard_tools(integrations: Option<&Value>) -> Map<String, Value> {
    let mut tools = Map::new();
    tools.insert(
        "self_config".into(),
        serde_json::json!({"enable_self_config": true}),
    );
    if let Some(integrations) = integrations {
        tools.insert("integrations".into(), integrations.clone());
    }
    tools
}

/// Check the self-config grant slice for native-authorized model rows. The
/// native authorization outcome is exercised by the signed database test.
#[test]
fn generated_self_config_job_guard_cases_drive_native_guard() {
    gents_lean_vocab::families::contracts_self_config_job_guard::replay(|case| {
        let held = OperatorGrants::default();
        let candidate = job_guard_tools(Some(
            &serde_json::to_value(&case.candidate_integrations).expect("integrations encode"),
        ));
        match case.writer.as_str() {
            "model" if case.selected_before => {
                let stored = case
                    .stored_integrations
                    .as_ref()
                    .map(|stored| serde_json::to_value(stored).expect("integrations encode"));
                guard_tools_keep_grants(&held, Some(&job_guard_tools(stored.as_ref())), &candidate)
                    .is_ok()
            }
            "model" => reselection_keeps_grants(&held, None, Some(&candidate)).is_ok(),
            other => panic!("{}: unknown writer {other:?}", case.name),
        }
    });
}

#[test]
fn every_tool_name_is_reserved_builtin() {
    for name in SELF_CONFIG_TOOL_NAMES {
        assert!(
            gents_documents::is_reserved_builtin_tool_name(name),
            "{name} must be reserved so write_tools declarations cannot shadow it"
        );
    }
}

#[test]
fn help_contracts_conform_to_canonical_types_and_enum_vocabulary() {
    let all_contracts = [
        "agent",
        "tools",
        "profile",
        "backend",
        "mcp-service",
        "automation",
        "datastore",
        "skill",
        "page",
        "agent-target",
        "execution",
    ]
    .into_iter()
    .flat_map(|resource| {
        help_patch_contracts(Some(resource))
            .as_array()
            .unwrap()
            .clone()
    })
    .collect::<Vec<_>>();
    for target in gents_documents::patch::ALL_SELF_CONFIG_TARGETS {
        let contract = all_contracts
            .iter()
            .find(|contract| contract["collection"] == target.collection_name())
            .unwrap_or_else(|| panic!("missing help contract for {}", target.collection_name()));
        let described = contract["field_shapes"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let writable = target
            .writable_fields()
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            described,
            writable,
            "{} help drift",
            target.collection_name()
        );
    }

    let tools = all_contracts
        .iter()
        .find(|contract| contract["collection"] == "Tools")
        .unwrap();
    let shapes = &tools["field_shapes"];
    let assert_fields = |shape: &Value, canonical: &[&str], name: &str| {
        let described = shape
            .as_object()
            .unwrap_or_else(|| panic!("{name} help shape must be an object"))
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let canonical = canonical.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(described, canonical, "{name} nested help drift");
    };
    use gents_documents::canonical_struct_fields;
    use gents_documents::*;
    assert_fields(
        &shapes["host"],
        canonical_struct_fields::<HostTools>().unwrap(),
        "host",
    );
    assert_fields(
        &shapes["host"]["files"],
        canonical_struct_fields::<FileTools>().unwrap(),
        "files",
    );
    assert_fields(
        &shapes["host"]["bash"],
        canonical_struct_fields::<BashTools>().unwrap(),
        "bash",
    );
    assert_fields(
        &shapes["host"]["cli"][0],
        canonical_struct_fields::<CliTool>().unwrap(),
        "cli[]",
    );
    assert_fields(
        &shapes["remote"],
        canonical_struct_fields::<RemoteTools>().unwrap(),
        "remote",
    );
    assert_fields(
        &shapes["agents"],
        canonical_struct_fields::<AgentTools>().unwrap(),
        "agents",
    );
    assert_fields(
        &shapes["built_ins"],
        canonical_struct_fields::<BuiltInTools>().unwrap(),
        "built_ins",
    );
    assert_fields(
        &shapes["built_ins"]["memory_recall"],
        canonical_struct_fields::<MemoryRecall>().unwrap(),
        "memory_recall",
    );
    assert_fields(
        &shapes["datastore"],
        canonical_struct_fields::<DatastoreTools>().unwrap(),
        "datastore",
    );
    assert_fields(
        &shapes["integrations"],
        canonical_struct_fields::<IntegrationTools>().unwrap(),
        "integrations",
    );
    assert_fields(
        &shapes["integrations"]["lsp"],
        canonical_struct_fields::<LspTools>().unwrap(),
        "lsp",
    );
    assert_fields(
        &shapes["self_config"],
        canonical_struct_fields::<SelfConfigTools>().unwrap(),
        "self_config",
    );

    let rendered = serde_json::to_string(&all_contracts).unwrap();
    let serialized_values = gents_inference::backends::provider::BackendProviderKind::ALL
        .into_iter()
        .map(|value| value.as_str())
        .chain(
            gents_documents::inference_defaults::ReasoningEffort::ALL
                .into_iter()
                .map(|value| value.as_str()),
        )
        .chain(
            gents_loop::openai_wire::OpenAiWireApi::ALL
                .into_iter()
                .map(|value| value.as_str()),
        )
        .chain(
            crate::native::CommandNetworkMode::ALL
                .into_iter()
                .map(|value| value.as_str()),
        );
    for value in serialized_values {
        assert!(
            rendered.contains(value),
            "canonical enum value {value:?} missing from help"
        );
    }
    for value in gents_documents::FileToolMode::ALL
        .into_iter()
        .map(|value| serde_json::to_value(value).unwrap())
        .chain(
            gents_documents::BashMode::ALL
                .into_iter()
                .map(|value| serde_json::to_value(value).unwrap()),
        )
        .chain(
            crate::native::CommandExecutionMode::ALL
                .into_iter()
                .map(|value| serde_json::to_value(value).unwrap()),
        )
        .chain(
            gents_documents::RemoteToolStyle::ALL
                .into_iter()
                .map(|value| serde_json::to_value(value).unwrap()),
        )
        .chain(
            gents_documents::ConcurrencyMode::ALL
                .into_iter()
                .map(|value| serde_json::to_value(value).unwrap()),
        )
        .chain(
            gents_inference::compaction::CompactionStrategy::ALL
                .into_iter()
                .map(|value| serde_json::to_value(value).unwrap()),
        )
    {
        let value = value.as_str().unwrap();
        assert!(
            rendered.contains(value),
            "canonical enum value {value:?} missing from help"
        );
    }
}

fn config(categories: &[&str]) -> SelfConfigToolConfig {
    SelfConfigToolConfig {
        enabled: true,
        agent_did: "beh-test".to_string(),
        memory_enabled: false,
        categories: categories.iter().map(|c| c.to_string()).collect(),
        no_lockout: false,
        preview: false,
        enable_pack_install: false,
        enable_pack_authority: false,
        write_collections: std::collections::BTreeSet::new(),
        enable_schema_tool: false,
        host_bash_write: false,
        process_ceiling: Default::default(),
        selected_plugins: Vec::new(),
        ceiling_plugins: None,
        registry_url: None,
        plugin_builder: None,
        ux_preview_assets: None,
        tenant_bounded: false,
        tenant_catalog_acp: false,
    }
}

#[nuclei::test]
async fn build_fails_closed_without_node_did() {
    let db = gents_store::test_support::TestStore::start(
        "self-config-empty-node-did",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let tools = build_self_config_tools(
        std::sync::Arc::default(),
        db.node.clone(),
        String::new(),
        None,
        &config(&["agent"]),
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    );
    assert!(
        tools.is_empty(),
        "an empty node DID must register no self-config tools"
    );
}

#[nuclei::test]
async fn build_registers_gated_family() {
    let db = gents_store::test_support::TestStore::start(
        "self-config-gated-family",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let tools = build_self_config_tools(
        std::sync::Arc::default(),
        db.node.clone(),
        "did:key:zSelfConfigTest".to_string(),
        None,
        &config(&["agent", "backend"]),
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    );
    assert_eq!(
        tools.len(),
        1,
        "self-configuration has one model-facing tool"
    );
    assert_eq!(tools[0].name(), CONFIG_TOOL_NAME);
    let definition = tools[0].definition(String::new()).await;
    assert!(
        definition.description.len() <= 700,
        "config description grew to {} chars",
        definition.description.len()
    );
    for core in [
        "native API",
        "[\"agent\",\"get\"]",
        "[\"help\"] lists granted resources",
    ] {
        assert!(definition.description.contains(core), "missing {core}");
    }
    for ungranted in [
        "Preview writes nothing.",
        "[\"validate\"]",
        "agent_did from create",
    ] {
        assert!(
            !definition.description.contains(ungranted),
            "ungranted hint leaked: {ungranted} in {}",
            definition.description
        );
    }
    assert_eq!(definition.parameters["required"], json!(["argv"]));
    let options_desc = definition.parameters["properties"]["options"]["description"]
        .as_str()
        .expect("options description");
    assert!(
        !options_desc.contains("options.profile"),
        "options description should omit options.profile without node grant: {options_desc}"
    );

    let mut full_cfg = config(&["node", "agent", "backend"]);
    full_cfg.preview = true;
    let full_tools = build_self_config_tools(
        std::sync::Arc::default(),
        db.node.clone(),
        "did:key:zSelfConfigTest".to_string(),
        None,
        &full_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    );
    let full_def = full_tools[0].definition(String::new()).await;
    assert!(
        full_def.description.len() <= 700,
        "full config description grew to {} chars",
        full_def.description.len()
    );
    for core in [
        "native API",
        "copy the exact agent_did",
        "Preview writes nothing.",
        "[\"validate\"] audits saved configuration",
        "[\"help\"] lists granted resources",
    ] {
        assert!(full_def.description.contains(core), "missing {core}");
    }
    let full_options_desc = full_def.parameters["properties"]["options"]["description"]
        .as_str()
        .expect("options description");
    assert!(
        full_options_desc.contains("options.profile"),
        "options description should highlight options.profile with node grant: {full_options_desc}"
    );
}

#[nuclei::test]
async fn config_help_and_argument_guidance_cover_standalone_tools_pack_export_and_agent_create_set()
{
    let db = gents_store::test_support::TestStore::start(
        "self-config-ergonomics-unit",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let mut cfg = config(&["node", "agent", "tools", "profile"]);
    cfg.enable_pack_install = true;
    cfg.process_ceiling.file_mode = gents_documents::FileToolMode::ReadWrite;
    let tools = build_self_config_tools(
        std::sync::Arc::default(),
        db.node.clone(),
        "did:key:zSelfConfigTest".to_string(),
        None,
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    );
    let tool = tools[0].as_ref();
    let call = |args: Value| async move {
        tool.call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    };
    let parse_err = |err: String| -> Value {
        serde_json::from_str(err.strip_prefix("tool call error: ").unwrap_or(&err))
            .unwrap_or_else(|e| panic!("{e}: {err}"))
    };

    let tools_help = call(json!({"argv": ["help", "tools"]}))
        .await
        .expect("help tools");
    assert!(
        tools_help.contains("WorkspaceRoot")
            && tools_help.contains("set.host.root")
            && tools_help.contains("tools get"),
        "{tools_help}"
    );

    for (standalone, expected_tool, expected_args) in [
        ("db", "db", json!({"argv": ["help"]})),
        ("write", "db", json!({"argv": ["help", "mutate"]})),
        ("mutate", "db", json!({"argv": ["help", "mutate"]})),
        ("query", "db", json!({"argv": ["help", "query"]})),
        ("schema", "db", json!({"argv": ["help", "schema"]})),
        ("p2p", "db", json!({"argv": ["help", "p2p"]})),
        ("script", "script", json!({"discover": "list"})),
    ] {
        let err = parse_err(
            call(json!({"argv": ["help", standalone]}))
                .await
                .unwrap_err()
                .to_string(),
        );
        let msg = err["error"].as_str().unwrap();
        assert!(
            msg.contains("standalone tool") && msg.contains(standalone),
            "{standalone}: {err}"
        );
        assert_eq!(
            err["recovery"]["next_call"],
            json!({"tool": expected_tool, "args": expected_args}),
            "{standalone}: {err}"
        );
    }

    let export_err = parse_err(
        call(json!({"argv": ["pack", "export"], "target_id": "my_pack"}))
            .await
            .unwrap_err()
            .to_string(),
    );
    let export_msg = export_err["error"].as_str().unwrap();
    assert!(
        export_msg.contains("target_id is not accepted by \"pack export\"")
            && export_msg.contains("options.dir")
            && export_msg.contains("options.version"),
        "{export_err}"
    );
    assert_eq!(
        export_err["recovery"]["next_call"],
        json!({"argv": ["pack", "export", "--help"]}),
        "{export_err}"
    );
    let export_help = call(export_err["recovery"]["next_call"].clone())
        .await
        .expect("pack export --help replays cleanly");
    assert!(
        export_help.contains("pack export NAME") && export_help.contains("dir"),
        "{export_help}"
    );

    let set_profile_err = parse_err(
        call(json!({
            "argv": ["agent", "create"],
            "set": {"profile": "main"},
            "options": {"display-name": "Helper", "system-prompt": "Help."}
        }))
        .await
        .unwrap_err()
        .to_string(),
    );
    assert_eq!(
        set_profile_err["recovery"]["next_call"],
        json!({
            "argv": ["agent", "create"],
            "options": {
                "display-name": "Helper",
                "profile": "main",
                "system-prompt": "Help."
            }
        }),
        "{set_profile_err}"
    );

    let set_no_profile_err = parse_err(
        call(json!({
            "argv": ["agent", "create"],
            "set": {"display_name": "Helper", "system_prompt": "Help."}
        }))
        .await
        .unwrap_err()
        .to_string(),
    );
    assert_eq!(
        set_no_profile_err["recovery"]["next_call"],
        json!({"argv": ["profile", "list"]}),
        "{set_no_profile_err}"
    );
}

#[test]
fn own_tools_timing_notes_tell_the_model_not_to_end_its_reply() {
    assert!(
        EFFECT_TIMING_NOTE.contains("next top-level tool call")
            && EFFECT_TIMING_NOTE.contains("without ending your reply")
            && !EFFECT_TIMING_NOTE.contains("from your next turn"),
        "{EFFECT_TIMING_NOTE}"
    );
    let rebound = crate::tools_rebinding::ToolsRebinding::Rebound {
        added: vec!["write".into()],
        removed: Vec::new(),
        waiting: Vec::new(),
    };
    let in_effect = super::rebinding::effect(&rebound).expect("rebound effect");
    assert!(
        in_effect.contains("next top-level tool call")
            && in_effect.contains("without ending your reply")
            && !in_effect.contains("your next turn"),
        "{in_effect}"
    );
    let waiting = crate::tools_rebinding::ToolsRebinding::Rebound {
        added: Vec::new(),
        removed: Vec::new(),
        waiting: vec![crate::tools_rebinding::WaitingItem {
            name: "agent".into(),
            reason: "agent disabled".into(),
        }],
    };
    let waiting_effect = super::rebinding::effect(&waiting).expect("waiting effect");
    assert!(
        waiting_effect.contains("next top-level tool call")
            && waiting_effect.contains("without ending your reply")
            && !waiting_effect.contains("your next turn"),
        "{waiting_effect}"
    );
}

#[nuclei::test]
async fn config_lists_emit_acp_scope_note_only_when_empty() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-acp-scope-note").await;
    let mut cfg = config(&[
        "node",
        "agent",
        "tools",
        "profile",
        "backend",
        "automation",
        "mcp_service",
        "policy",
    ]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();
    let call_list = |resource: &'static str| async move {
        let raw = tool
            .call(
                json!({"argv": [resource, "list"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{resource} list failed: {error}"));
        serde_json::from_str::<Value>(&raw)
            .unwrap_or_else(|error| panic!("{resource} list invalid json ({error}): {raw}"))
    };

    for empty_resource in [
        "task",
        "trigger",
        "schedule",
        "event-source",
        "execution",
        "mcp-service",
        "skill",
    ] {
        let output = call_list(empty_resource).await;
        assert_eq!(output["page"]["total"], 0, "{empty_resource}: {output}");
        assert_eq!(
            output["items"].as_array().map(Vec::len),
            Some(0),
            "{empty_resource}: {output}"
        );
        let scope_note = output["scope_note"].as_str().unwrap_or_else(|| {
            panic!("{empty_resource} empty list must emit scope_note: {output}")
        });
        let expected_note = if matches!(
            empty_resource,
            "task" | "trigger" | "schedule" | "event-source"
        ) {
            command::inventory::EMPTY_ACP_LIST_SCOPE_NOTE.to_owned()
        } else {
            command::inventory::empty_list_scope_note(0, empty_resource).unwrap()
        };
        assert_eq!(scope_note, expected_note);
        assert!(
            scope_note.contains("either none exist yet")
                && scope_note.contains("ACP")
                && scope_note.contains("DID")
                && scope_note.contains(r#"config ["policy","get"]"#)
                && scope_note.contains(r#"["help","policy"]"#)
                && !scope_note.contains("CLI")
                && !scope_note.contains("gents "),
            "{empty_resource} unexpected scope_note: {scope_note}"
        );
        if !matches!(
            empty_resource,
            "task" | "trigger" | "schedule" | "event-source"
        ) {
            assert!(
                scope_note.contains(&format!(r#"config ["help","{empty_resource}"]"#)),
                "{empty_resource} scope_note should name its help call: {scope_note}"
            );
        }
    }

    for populated_resource in ["agent", "profile", "context"] {
        let output = call_list(populated_resource).await;
        assert!(
            output["page"]["total"].as_u64().unwrap_or(0) > 0,
            "{populated_resource} should be populated: {output}"
        );
        assert!(
            output.get("scope_note").is_none(),
            "{populated_resource} non-empty list must omit scope_note: {output}"
        );
    }

    // A managed agent with collection-read NAC permission but no ACP read grant
    // on User-owned agents sees an empty agent list accompanied by scope_note.
    let guest_binding =
        gents_store::identity::provision_agent_identity(agent_home.node_identity.as_ref())
            .expect("provision guest binding");
    let guest = gents_store::identity::resolve_agent_identity(
        agent_home.node_identity.as_ref(),
        &guest_binding,
    )
    .expect("resolve guest managed agent identity");
    let guest_did = identity::Did::new(guest.did()).expect("guest did");
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::CollectionGet,
    ] {
        agent_home
            .user_access
            .grant_node_permission(&guest_did, permission)
            .await
            .expect("grant guest read permission");
    }
    let mut guest_cfg = config(&["node", "agent"]);
    guest_cfg.agent_did = guest.did().to_owned();
    let guest_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        guest,
        agent_home.node_identity.clone(),
        &guest_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build guest self-config tool");
    let guest_agents_raw = guest_tools[0]
        .call(
            json!({"argv": ["agent", "list"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("guest agent list");
    let guest_agents: Value = serde_json::from_str(&guest_agents_raw).expect("guest agents json");
    assert_eq!(guest_agents["page"]["total"], 0, "{guest_agents}");
    let guest_scope_note = guest_agents["scope_note"]
        .as_str()
        .expect("guest agent list must emit scope_note");
    assert_eq!(
        Some(guest_scope_note),
        command::inventory::empty_list_scope_note(0, "agent").as_deref(),
        "{guest_agents}"
    );
    assert!(
        guest_scope_note.contains("ACP")
            && guest_scope_note.contains(r#"config ["policy","get"]"#)
            && guest_scope_note.contains(r#"["help","policy"]"#),
        "guest agent scope_note must still name the ACP path: {guest_scope_note}"
    );
}

#[nuclei::test]
async fn automation_inventory_lists_acp_readable_sibling_and_unattached_documents() {
    use gents_protocol::document_query::{
        fields::{event_source, schedule, task, trigger},
        Create, Input,
    };
    use gents_protocol::graphql::extract_mutation_doc_id;

    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-automation-list-scope").await;
    let node_did = agent_home.node_did().to_owned();
    let caller_did = identity::Did::new(agent_home.agent_did()).expect("caller did");

    let sibling_binding = agent_home
        .create_agent("Sibling", &gents_documents::test_support::AdmitAllProfiles)
        .await;
    let sibling_did = sibling_binding.agent_did.clone();
    let sibling_access = agent_home.agent_access(&sibling_binding);

    let sibling_task_resp = sibling_access
        .write_rendered(
            "test.automation_inventory.sibling_task",
            &Create::new(
                Input::new()
                    .set(task::NODE_DID, &node_did)
                    .set(task::TASK_ID, "sibling-task")
                    .set(task::AGENT_DID, &sibling_did)
                    .set(task::PROMPT_TEMPLATE, "Sibling prompt")
                    .set(task::ENABLED, true),
            )
            .render(),
        )
        .await
        .expect("create sibling task");
    let sibling_task_doc =
        extract_mutation_doc_id(&sibling_task_resp, "Task").expect("sibling task doc id");
    sibling_access
        .add_actor_relationship("Task", &sibling_task_doc, "reader", &caller_did)
        .await
        .expect("grant caller reader on sibling task");

    sibling_access
        .write_rendered(
            "test.automation_inventory.private_sibling_task",
            &Create::new(
                Input::new()
                    .set(task::NODE_DID, &node_did)
                    .set(task::TASK_ID, "private-sibling-task")
                    .set(task::AGENT_DID, &sibling_did)
                    .set(task::PROMPT_TEMPLATE, "Private sibling prompt")
                    .set(task::ENABLED, true),
            )
            .render(),
        )
        .await
        .expect("create private sibling task");

    let sibling_trigger_resp = sibling_access
        .write_rendered(
            "test.automation_inventory.sibling_trigger",
            &Create::new(
                Input::new()
                    .set(trigger::NODE_DID, &node_did)
                    .set(trigger::TRIGGER_ID, "sibling-trigger")
                    .set(trigger::TASK_ID, "sibling-task")
                    .set(
                        trigger::SOURCE,
                        json!({"kind": "schedule", "schedule_id": "sibling-schedule"}),
                    )
                    .set(trigger::ENABLED, true),
            )
            .render(),
        )
        .await
        .expect("create sibling trigger");
    let sibling_trigger_doc =
        extract_mutation_doc_id(&sibling_trigger_resp, "Trigger").expect("sibling trigger doc id");
    sibling_access
        .add_actor_relationship("Trigger", &sibling_trigger_doc, "reader", &caller_did)
        .await
        .expect("grant caller reader on sibling trigger");

    sibling_access
        .write_rendered(
            "test.automation_inventory.private_sibling_trigger",
            &Create::new(
                Input::new()
                    .set(trigger::NODE_DID, &node_did)
                    .set(trigger::TRIGGER_ID, "private-sibling-trigger")
                    .set(trigger::TASK_ID, "private-sibling-task")
                    .set(
                        trigger::SOURCE,
                        json!({"kind": "schedule", "schedule_id": "sibling-schedule"}),
                    )
                    .set(trigger::ENABLED, true),
            )
            .render(),
        )
        .await
        .expect("create private sibling trigger");

    agent_home
        .agent_access
        .write_rendered(
            "test.automation_inventory.unattached_schedule",
            &Create::new(
                Input::new()
                    .set(schedule::NODE_DID, &node_did)
                    .set(schedule::SCHEDULE_ID, "unattached-schedule")
                    .set(
                        schedule::CADENCE,
                        json!({"kind": "interval", "interval_secs": 300}),
                    ),
            )
            .render(),
        )
        .await
        .expect("create unattached schedule");

    agent_home
        .agent_access
        .write_rendered(
            "test.automation_inventory.unattached_event_source",
            &Create::new(
                Input::new()
                    .set(event_source::NODE_DID, &node_did)
                    .set(event_source::EVENT_SOURCE_ID, "unattached-source")
                    .set(event_source::SOURCE_COLLECTION, "Handoff"),
            )
            .render(),
        )
        .await
        .expect("create unattached event source");

    let mut cfg = config(&["node", "automation"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();

    for (resource, id_field, expected_id) in [
        ("task", "task_id", "sibling-task"),
        ("trigger", "trigger_id", "sibling-trigger"),
        ("schedule", "schedule_id", "unattached-schedule"),
        ("event-source", "event_source_id", "unattached-source"),
    ] {
        let raw = tool
            .call(
                json!({"argv": [resource, "list"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{resource} list failed: {error}"));
        let output: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{resource} list invalid json ({error}): {raw}"));
        assert_eq!(output["page"]["total"], 1, "{resource}: {output}");
        let ids: Vec<&str> = output["items"]
            .as_array()
            .expect("items array")
            .iter()
            .filter_map(|item| item[id_field].as_str())
            .collect();
        assert_eq!(ids, vec![expected_id], "{resource}: {output}");
        assert_eq!(
            output["note"], "Inventory is read-only and does not rebind any agent.",
            "{resource}: {output}"
        );
        assert!(
            output.get("scope_note").is_none(),
            "{resource} non-empty list must omit scope_note: {output}"
        );
    }
}

#[nuclei::test]
async fn selected_agent_reads_scope_automation_to_selected_agent_under_invoker_acp() {
    use gents_protocol::document_query::{
        fields::{event_source, schedule, task, trigger},
        Create, Input,
    };

    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-selected-agent-automation")
            .await;
    let node_did = agent_home.node_identity.did().to_owned();
    let engineer_did = agent_home.agent_did().to_owned();
    agent_home
        .user_access
        .transact_write("test.grant_node_administration", move |txn| {
            let node_did = node_did.clone();
            let engineer_did = engineer_did.clone();
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, &node_did, &engineer_did).await
            })
        })
        .await
        .expect("grant node administration to engineer");
    let mut cfg = config(&[
        "node",
        "agent",
        "tools",
        "profile",
        "backend",
        "automation",
        "policy",
    ]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();
    let call_ok = |payload: Value| async move {
        let raw = tool
            .call(
                payload.to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("call {payload} failed: {error}"));
        serde_json::from_str::<Value>(&raw)
            .unwrap_or_else(|error| panic!("call {payload} invalid json ({error}): {raw}"))
    };
    let call_err = |payload: Value| async move {
        let error = tool
            .call(
                payload.to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect_err(&format!("expected call {payload} to fail"));
        let raw = error.to_string();
        let json_body = raw.strip_prefix("tool call error: ").unwrap_or(&raw);
        serde_json::from_str::<Value>(json_body)
            .unwrap_or_else(|parse| panic!("error invalid json ({parse}): {raw}"))
    };

    let sibling = agent_home
        .create_agent("Sibling", &gents_inference::resolved::ProviderProfilePolicy)
        .await;
    let sibling_access = agent_home.home.agent_access(&sibling);
    let sibling_did = sibling.agent_did;
    assert_ne!(sibling_did, agent_home.agent_did());

    for payload in [
        json!({"argv": ["schedule", "create"], "target_id": "engineer-schedule", "set": {"cadence": {"kind": "interval", "interval_secs": 300}}}),
        json!({"argv": ["event-source", "create"], "target_id": "engineer-source", "set": {"source_collection": "FireOutcome"}}),
        json!({"argv": ["task", "create"], "target_id": "engineer-task", "set": {"prompt_template": "engineer work"}}),
        json!({"argv": ["trigger", "create"], "target_id": "engineer-schedule-trigger", "set": {"task_id": "engineer-task", "source": {"kind": "schedule", "schedule_id": "engineer-schedule"}}}),
        json!({"argv": ["trigger", "create"], "target_id": "engineer-event-trigger", "set": {"task_id": "engineer-task", "source": {"kind": "event", "event_source_id": "engineer-source"}}}),
        json!({"argv": ["schedule", "create"], "target_id": "sibling-schedule", "set": {"cadence": {"kind": "interval", "interval_secs": 600}}}),
        json!({"argv": ["event-source", "create"], "target_id": "sibling-source", "set": {"source_collection": "FireOutcome"}}),
        json!({"argv": ["task", "create"], "target_id": "sibling-task", "options": {"agent": sibling_did}, "set": {"prompt_template": "sibling work"}}),
        json!({"argv": ["trigger", "create"], "target_id": "sibling-schedule-trigger", "options": {"agent": sibling_did}, "set": {"task_id": "sibling-task", "source": {"kind": "schedule", "schedule_id": "sibling-schedule"}}}),
        json!({"argv": ["trigger", "create"], "target_id": "sibling-event-trigger", "options": {"agent": sibling_did}, "set": {"task_id": "sibling-task", "source": {"kind": "event", "event_source_id": "sibling-source"}}}),
    ] {
        call_ok(payload).await;
    }

    let node_did = agent_home.node_identity.did();
    let private_mutations = [
        Create::new(
            Input::new()
                .set(schedule::NODE_DID, node_did)
                .set(schedule::SCHEDULE_ID, "sibling-private-schedule")
                .set(
                    schedule::CADENCE,
                    json!({"kind": "interval", "interval_secs": 900}),
                ),
        )
        .render(),
        Create::new(
            Input::new()
                .set(event_source::NODE_DID, node_did)
                .set(event_source::EVENT_SOURCE_ID, "sibling-private-source")
                .set(event_source::SOURCE_COLLECTION, "FireOutcome"),
        )
        .render(),
        Create::new(
            Input::new()
                .set(task::NODE_DID, node_did)
                .set(task::TASK_ID, "sibling-private-task")
                .set(task::AGENT_DID, sibling_did.as_str())
                .set(task::PROMPT_TEMPLATE, "private sibling work")
                .set(task::ENABLED, true),
        )
        .render(),
        Create::new(
            Input::new()
                .set(trigger::NODE_DID, node_did)
                .set(trigger::TRIGGER_ID, "sibling-private-schedule-trigger")
                .set(trigger::TASK_ID, "sibling-private-task")
                .set(
                    trigger::SOURCE,
                    json!({"kind": "schedule", "schedule_id": "sibling-private-schedule"}),
                )
                .set(trigger::ENABLED, true),
        )
        .render(),
        Create::new(
            Input::new()
                .set(trigger::NODE_DID, node_did)
                .set(trigger::TRIGGER_ID, "sibling-private-event-trigger")
                .set(trigger::TASK_ID, "sibling-private-task")
                .set(
                    trigger::SOURCE,
                    json!({"kind": "event", "event_source_id": "sibling-private-source"}),
                )
                .set(trigger::ENABLED, true),
        )
        .render(),
    ];
    sibling_access
        .transact_write("test.private_sibling_automations", |txn| {
            let private_mutations = &private_mutations;
            Box::pin(async move {
                for mutation in private_mutations {
                    txn.run(mutation).await?;
                }
                Ok::<_, gents_store::config_client::ConfigClientError>(())
            })
        })
        .await
        .expect("write private sibling automations as sibling");

    let ids = |automation: &Value, kind: &str, field: &str| -> Vec<String> {
        automation[kind]
            .as_array()
            .unwrap_or_else(|| panic!("missing automation.{kind}: {automation}"))
            .iter()
            .map(|row| {
                row[field]
                    .as_str()
                    .unwrap_or_else(|| panic!("missing {kind}.{field}: {row}"))
                    .to_owned()
            })
            .collect()
    };

    let sibling_agent_get = call_ok(json!({
        "argv": ["agent", "get"],
        "target_id": sibling_did,
    }))
    .await;
    let sibling_get = call_ok(json!({
        "argv": ["get"],
        "options": {"agent": sibling_did},
    }))
    .await;
    for (label, automation) in [
        (
            "agent get <sibling>",
            &sibling_agent_get["effective_config"]["automation"],
        ),
        ("get --agent <sibling>", &sibling_get["automation"]),
    ] {
        assert_eq!(
            ids(automation, "Task", "task_id"),
            vec!["sibling-task"],
            "{label}: {automation}"
        );
        assert_eq!(
            ids(automation, "Trigger", "trigger_id"),
            vec!["sibling-event-trigger", "sibling-schedule-trigger"],
            "{label}: {automation}"
        );
        assert_eq!(
            ids(automation, "Schedule", "schedule_id"),
            vec!["sibling-schedule"],
            "{label}: {automation}"
        );
        assert_eq!(
            ids(automation, "EventSource", "event_source_id"),
            vec!["sibling-source"],
            "{label}: {automation}"
        );
    }

    let sibling_task = call_ok(json!({
        "argv": ["automation", "get", "task", "sibling-task"],
        "options": {"agent": sibling_did},
    }))
    .await;
    assert_eq!(sibling_task["document"]["task_id"], "sibling-task");

    let unreachable = call_err(json!({
        "argv": ["automation", "get", "task", "engineer-task"],
        "options": {"agent": sibling_did},
    }))
    .await;
    assert_eq!(
        unreachable["recovery"]["next_call"],
        json!({"argv": ["task", "get"], "target_id": "engineer-task"}),
        "{unreachable}"
    );
    let direct_task = call_ok(unreachable["recovery"]["next_call"].clone()).await;
    assert_eq!(direct_task["document"]["task_id"], "engineer-task");

    let private_err = call_err(json!({
        "argv": ["automation", "get", "task", "sibling-private-task"],
        "options": {"agent": sibling_did},
    }))
    .await;
    assert_eq!(
        private_err["recovery"]["next_call"],
        json!({"argv": ["task", "get"], "target_id": "sibling-private-task"}),
        "{private_err}"
    );

    let self_agent_get = call_ok(json!({"argv": ["agent", "get"]})).await;
    let self_automation = &self_agent_get["effective_config"]["automation"];
    assert_eq!(
        ids(self_automation, "Task", "task_id"),
        vec!["engineer-task"],
        "{self_automation}"
    );
    assert_eq!(
        ids(self_automation, "Trigger", "trigger_id"),
        vec!["engineer-event-trigger", "engineer-schedule-trigger"],
        "{self_automation}"
    );
    assert_eq!(
        ids(self_automation, "Schedule", "schedule_id"),
        vec!["engineer-schedule"],
        "{self_automation}"
    );
    assert_eq!(
        ids(self_automation, "EventSource", "event_source_id"),
        vec!["engineer-source"],
        "{self_automation}"
    );
}

#[nuclei::test]
async fn config_options_accept_snake_case_and_reject_invalid_misplaced_and_duplicate_keys() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-snake-options").await;
    let node_did = agent_home.node_identity.did().to_owned();
    let engineer_did = agent_home.agent_did().to_owned();
    agent_home
        .user_access
        .transact_write("test.grant_node_administration", move |txn| {
            let node_did = node_did.clone();
            let engineer_did = engineer_did.clone();
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, &node_did, &engineer_did).await
            })
        })
        .await
        .expect("grant node administration");
    let mut cfg = config(&["node", "agent", "tools", "profile", "automation"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    cfg.preview = true;
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();
    let call = |args: Value| async move {
        tool.call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    };

    call(json!({
        "argv": ["tools", "update"],
        "set": {"built_ins": {"enable_schema_tool": true, "enable_p2p_tool": true}}
    }))
    .await
    .expect("enable schema and p2p tools");

    let refused = call(json!({
        "argv": ["tools", "update"],
        "set": {"built_ins": {"enable_schema_tool": true}}
    }))
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains("allow_drop"), "{refused}");

    call(json!({
        "argv": ["tools", "update"],
        "options": {"allow_drop": ["built_ins"]},
        "set": {"built_ins": {"enable_schema_tool": true}}
    }))
    .await
    .expect("snake_case allow_drop accepted");

    call(json!({
        "argv": ["tools", "update"],
        "options": {"allow-drop": ["built_ins"]},
        "set": {"built_ins": {}}
    }))
    .await
    .expect("kebab-case allow-drop continues to work");

    let profiles: Value = serde_json::from_str(
        &call(json!({"argv": ["profile", "list"]}))
            .await
            .expect("list profiles"),
    )
    .expect("profile list json");
    let profile_id = profiles["items"][0]["profile_id"]
        .as_str()
        .expect("published profile_id")
        .to_owned();
    let preview: Value = serde_json::from_str(
        &call(json!({
            "argv": ["agent", "preview", "create"],
            "options": {
                "display_name": "Snake Helper",
                "system_prompt": "Help cleanly.",
                "profile": profile_id
            }
        }))
        .await
        .expect("snake_case agent preview create options"),
    )
    .expect("agent preview json");
    assert_eq!(preview["committed"], false, "{preview}");

    let duplicate_err = call(json!({
        "argv": ["tools", "update"],
        "options": {"allow_drop": ["built_ins"], "allow-drop": ["host"]},
        "set": {"built_ins": {}}
    }))
    .await
    .unwrap_err()
    .to_string();
    assert!(
        duplicate_err.contains("duplicate option --allow-drop"),
        "{duplicate_err}"
    );

    for conflicting_argv in [
        json!(["tools", "update", "--allow-drop", "built_ins"]),
        json!(["tools", "update", "--allow-drop=built_ins"]),
    ] {
        let conflict_err = call(json!({
            "argv": conflicting_argv,
            "options": {"allow_drop": ["built_ins"]},
            "set": {"built_ins": {}}
        }))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            conflict_err.contains("option --allow-drop supplied in both argv and options"),
            "{conflicting_argv}: {conflict_err}"
        );
    }

    for invalid_key in [
        "",
        "_allow_drop",
        "-allow-drop",
        "allow_drop_",
        "allow-drop-",
        "allow__drop",
        "allow--drop",
        "allow_-drop",
        "allow-_drop",
        "AllowDrop",
        "--allow-drop",
        "1option",
        "set",
        "clear",
        "target_id",
        "target-id",
        "argv",
        "experience",
    ] {
        let err = call(json!({
            "argv": ["agent", "list"],
            "options": {invalid_key: "value"}
        }))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("invalid options key"),
            "{invalid_key:?}: {err}"
        );
    }

    for (argv, key) in [
        (json!(["context", "update"]), "display_name"),
        (json!(["context", "update"]), "system_prompt"),
        (json!(["execution", "create"]), "display_name"),
    ] {
        let err = call(json!({
            "argv": argv,
            "target_id": "doc-1",
            "options": {key: "Value"}
        }))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("fields belong in set, not options")
                && err.contains(&format!("set.{key}")),
            "{key}: {err}"
        );
    }
}

#[nuclei::test]
async fn config_options_marshal_boolean_switch_flags_for_agent_and_pack_commands() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-boolean-switches").await;
    let node_did = agent_home.node_identity.did().to_owned();
    let engineer_did = agent_home.agent_did().to_owned();
    agent_home
        .user_access
        .transact_write("test.grant_node_administration", move |txn| {
            let node_did = node_did.clone();
            let engineer_did = engineer_did.clone();
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, &node_did, &engineer_did).await
            })
        })
        .await
        .expect("grant node administration");
    let mut cfg = config(&["node", "agent", "tools", "profile"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    cfg.enable_pack_install = true;
    cfg.preview = true;
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();
    let call = |args: Value| async move {
        tool.call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    };

    let profiles: Value = serde_json::from_str(
        &call(json!({"argv": ["profile", "list"]}))
            .await
            .expect("list profiles"),
    )
    .expect("profile list json");
    let profile_id = profiles["items"][0]["profile_id"]
        .as_str()
        .expect("published profile_id")
        .to_owned();

    let preview_default_true: Value = serde_json::from_str(
        &call(json!({
            "argv": ["agent", "preview", "create"],
            "options": {
                "display_name": "Default Switch True",
                "system_prompt": "Help cleanly.",
                "profile": profile_id,
                "default": true
            }
        }))
        .await
        .expect("agent preview create with default: true"),
    )
    .expect("preview json");
    assert_eq!(
        preview_default_true["committed"], false,
        "{preview_default_true}"
    );
    assert_eq!(
        preview_default_true["admitted"], true,
        "{preview_default_true}"
    );
    assert_eq!(
        preview_default_true["make_default"], true,
        "{preview_default_true}"
    );

    let preview_default_false: Value = serde_json::from_str(
        &call(json!({
            "argv": ["agent", "preview", "create"],
            "options": {
                "display_name": "Default Switch False",
                "system_prompt": "Help cleanly.",
                "profile": profile_id,
                "default": false
            }
        }))
        .await
        .expect("agent preview create with default: false"),
    )
    .expect("preview json");
    assert_eq!(
        preview_default_false["committed"], false,
        "{preview_default_false}"
    );
    assert_eq!(
        preview_default_false["admitted"], true,
        "{preview_default_false}"
    );
    assert_eq!(
        preview_default_false["make_default"], false,
        "{preview_default_false}"
    );

    // pack preview remove with {with_collections: true|false} must reach the pack installer
    // (not-installed error) rather than failing argument parsing with an unexpected positional.
    for (with_collections, edited) in [(true, Some("keep")), (false, None)] {
        let mut options = serde_json::Map::from_iter([(
            "with_collections".to_owned(),
            Value::Bool(with_collections),
        )]);
        if let Some(edited) = edited {
            options.insert("edited".to_owned(), Value::String(edited.to_owned()));
        }
        let err = call(json!({
            "argv": ["pack", "preview", "remove", "acme/not_installed"],
            "options": options
        }))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("acme/not_installed is not installed; see pack list"),
            "with_collections={with_collections}: {err}"
        );
    }

    // pack preview wire with {remove: true|false} must reach the pack installer cleanly.
    for remove in [true, false] {
        let err = call(json!({
            "argv": ["pack", "preview", "wire", "acme/not_installed"],
            "options": {"remove": remove}
        }))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("pack wire requires a runtime plugin home"),
            "remove={remove}: {err}"
        );
    }

    // Value-taking boolean option --page on pack scaffold is preserved as a value flag.
    let scaffold_err = call(json!({
        "argv": ["pack", "scaffold", "demo"],
        "options": {"page": true}
    }))
    .await
    .unwrap_err()
    .to_string();
    assert!(
        scaffold_err.contains("requires effective file permission"),
        "{scaffold_err}"
    );

    // Non-boolean value on a boolean switch is rejected clearly.
    for bad in [
        json!({"argv": ["pack", "preview", "remove", "acme/not_installed"], "options": {"with_collections": "yes"}}),
        json!({"argv": ["pack", "preview", "wire", "acme/not_installed"], "options": {"remove": 1}}),
        json!({"argv": ["agent", "preview", "create"], "options": {"profile": profile_id, "default": "true"}}),
    ] {
        let err = call(bad.clone()).await.unwrap_err().to_string();
        assert!(
            err.contains("is a boolean switch; pass true or false"),
            "{bad}: {err}"
        );
    }

    // Supplying the same switch in both argv and options is refused even when options is false.
    let conflict = call(json!({
        "argv": ["pack", "preview", "remove", "acme/not_installed", "--with-collections"],
        "options": {"with_collections": false}
    }))
    .await
    .unwrap_err()
    .to_string();
    assert!(
        conflict.contains("option --with-collections supplied in both argv and options"),
        "{conflict}"
    );

    // Help detection recognizes switch flags as taking no value before --help.
    assert!(is_help_call(&json!({
        "argv": ["pack", "remove", "--with-collections", "--help"]
    })));
    assert!(is_help_call(&json!({
        "argv": ["pack", "wire", "--remove", "--help"]
    })));
    assert!(is_help_call(&json!({
        "argv": ["agent", "create", "--default", "--help"]
    })));

    // A switch option on a command that does not accept it is still rejected, not silently dropped.
    let unrelated = call(json!({
        "argv": ["agent", "list"],
        "options": {"default": false}
    }))
    .await
    .unwrap_err()
    .to_string();
    assert!(
        unrelated.contains("unknown read option --default"),
        "{unrelated}"
    );
}

/// Under `Keep` an edited live `Tools` row outlives the shipped one, so a pack
/// that newly selects it hands over the live row's grants.
#[nuclei::test]
async fn a_kept_live_tools_row_bounds_what_a_pack_may_select() {
    use gents_documents::test_support::desired_state_fixtures::{apply, canonical, config};
    use gents_pack::pack::DriftPolicy;
    use gents_store::collection::Collection;

    let home = gents_documents::test_support::SignedHome::start(
        "pack-grants-guard-keep",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let owner = home.node_did().to_owned();
    apply(
        &home.user_access,
        vec![config(
            Collection::Tools,
            canonical(
                Collection::Tools,
                &owner,
                json!({"tools_id": "shared", "self_config": {"enable_pack_authority": true}}),
            ),
        )],
    )
    .await
    .unwrap();
    let shipped: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "shared", "node_did": owner}],
        "contexts": [{"context_id": "fresh", "node_did": owner, "tools_id": "shared"}],
    }))
    .unwrap();
    let check = |drift: DriftPolicy| {
        let guard = Arc::new(
            super::pack_documents::PackGrantsGuard::new(
                OperatorGrants::default(),
                false,
                owner.clone(),
                drift,
                std::iter::once(super::pack_documents::PackGrantScope {
                    coordinate: "acme/shared",
                    config: &shipped,
                }),
            )
            .unwrap(),
        );
        let declared = Arc::new(super::pack_documents::DeclaredCollectionsByPack::new());
        let access = &home.user_access;
        async move {
            access
                .transact_readonly("test.pack_tools_grants", |txn| {
                    let guard = guard.clone();
                    let declared = declared.clone();
                    Box::pin(async move { guard.check_in_txn(txn, &declared).await })
                })
                .await
        }
    };
    check(DriftPolicy::Overwrite).await.unwrap();
    let refused = check(DriftPolicy::Keep).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("enable_pack_authority"),
        "{refused:#}"
    );
}

#[nuclei::test]
async fn event_source_create_refuses_protected_collections() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-event-source-protected").await;
    let mut cfg = config(&["automation"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();

    for collection in gents_documents::PROTECTED_DATASTORE_COLLECTIONS {
        let payload = json!({
            "argv": ["event-source", "create"],
            "target_id": format!("protected-{collection}"),
            "set": {"source_collection": collection},
        });
        let err = tool
            .call(
                payload.to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect_err(&format!(
                "event-source create must refuse protected collection {collection}"
            ));
        let msg = err.to_string();
        assert!(
            msg.contains("protected") && msg.contains(collection),
            "expected protected-collection refusal for {collection}, got: {msg}"
        );
    }
}

#[nuclei::test]
async fn tools_get_resolves_semantic_tools_id_for_agent_did_and_warns_on_empty_remote_tool_names() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-semantic-tools-id").await;
    let owner = agent_home.node_identity.did().to_owned();
    let clerk_binding =
        gents_store::identity::provision_agent_identity(agent_home.node_identity.as_ref()).unwrap();
    let clerk_did = clerk_binding.agent_did.clone();
    let default_profile = agent_home
        .user_access
        .execute("{ InferenceProfile(limit: 1) { profile_id } }")
        .await
        .unwrap()["data"]["InferenceProfile"][0]["profile_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut plan_docs: Vec<gents_documents::DesiredStateApplyDocument> =
        ["berthline", "svc-a", "svc-b", "svc-c", "svc-d", "svc-e"]
            .into_iter()
            .map(|id| gents_documents::DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::ToolServiceRegistry,
                add: json!({
                    "node_did": owner,
                    "service_id": id,
                    "display_name": id,
                    "endpoint_url": format!("https://{id}.invalid/mcp"),
                    "enabled": true,
                }),
                update: json!({
                    "node_did": owner,
                    "service_id": id,
                    "display_name": id,
                    "endpoint_url": format!("https://{id}.invalid/mcp"),
                    "enabled": true,
                }),
            })
            .collect();
    plan_docs.extend([
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: json!({
                "node_did": owner,
                "tools_id": "clerk-tools",
                "display_name": "Clerk",
                "datastore": {
                    "write_collections": ["Note"],
                    "enable_defra_query": true,
                    "defra_query_collections": ["Note"],
                },
            }),
            update: json!({
                "node_did": owner,
                "tools_id": "clerk-tools",
                "display_name": "Clerk",
                "datastore": {
                    "write_collections": ["Note"],
                    "enable_defra_query": true,
                    "defra_query_collections": ["Note"],
                },
            }),
        },
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::AgentContext,
            add: json!({
                "node_did": owner,
                "context_id": "clerk-context",
                "system_prompt": "Handle desk queries.",
                "tools_id": "clerk-tools",
            }),
            update: json!({
                "node_did": owner,
                "context_id": "clerk-context",
                "system_prompt": "Handle desk queries.",
                "tools_id": "clerk-tools",
            }),
        },
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Agent,
            add: json!({
                "node_did": owner,
                "agent_did": clerk_did,
                "creation_nonce": clerk_binding.creation_nonce,
                "display_name": "Clerk",
                "context_id": "clerk-context",
                "inference_profile_id": default_profile,
                "enabled": true,
            }),
            update: json!({
                "node_did": owner,
                "agent_did": clerk_did,
                "creation_nonce": clerk_binding.creation_nonce,
                "display_name": "Clerk",
                "context_id": "clerk-context",
                "inference_profile_id": default_profile,
                "enabled": true,
            }),
        },
    ]);
    let plan = gents_documents::DesiredStateApplyPlan::new(plan_docs).unwrap();
    agent_home
        .user_access
        .transact_write("test.seed_semantic_clerk", |txn| {
            let plan = &plan;
            let node_did = owner.as_str();
            let admin_agent = agent_home.agent_did();
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                gents_documents::grant_node_administration(txn, node_did, admin_agent).await
            })
        })
        .await
        .unwrap();

    let mut cfg = config(&["node", "tools", "mcp_service"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    cfg.preview = true;
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();

    let err = tool
        .call(
            json!({"argv": ["tools", "get", clerk_did]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("\"clerk-tools\"") && err.contains(&clerk_did),
        "expected semantic tools_id guidance for agent DID: {err}"
    );

    // Editing a foreign agent's Tools with DropsSettings qualifies ["tools","get","clerk-tools"].
    let drop_err = tool
        .call(
            json!({
                "argv": ["tools", "preview", "update"],
                "options": {"agent": clerk_did},
                "set": {
                    "datastore": {"write_collections": ["Note"]}
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    let drop_json: Value = serde_json::from_str(
        drop_err
            .strip_prefix("tool call error: ")
            .unwrap_or(&drop_err),
    )
    .unwrap_or_else(|e| panic!("{e}: {drop_err}"));
    assert!(
        drop_json["error"]
            .as_str()
            .is_some_and(|s| s.contains(r#"["tools","get","clerk-tools"]"#)
                && s.contains("Current stored group(s) to merge into set:")),
        "foreign DropsSettings error should qualify tools_id and echo stored groups: {drop_err}"
    );

    let warned = tool
        .call(
            json!({
                "argv": ["tools", "preview", "update"],
                "set": {
                    "remote": {
                        "services": [{
                            "mcp_service_id": "berthline",
                            "required": true,
                            "style": "flat",
                            "tool_names": []
                        }]
                    }
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&warned).unwrap();
    let warnings = parsed["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 1, "{warned}");
    assert!(
        warnings[0]
            .as_str()
            .is_some_and(|s| s.contains("empty tool_names") && s.contains("berthline")),
        "expected empty tool_names warning: {warned}"
    );

    // Multiple empty services stay bounded to 1 concise warning on remote save,
    // and non-remote patches (e.g. display_name) emit zero warnings.
    let multi_services: Vec<Value> = ["svc-a", "svc-b", "svc-c", "svc-d", "svc-e"]
        .into_iter()
        .map(|id| {
            json!({
                "mcp_service_id": id,
                "required": true,
                "style": "flat",
                "tool_names": []
            })
        })
        .collect();
    let multi_saved = tool
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {"remote": {"services": multi_services}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    let multi_parsed: Value = serde_json::from_str(&multi_saved).unwrap();
    let multi_warnings = multi_parsed["warnings"]
        .as_array()
        .expect("bounded warnings");
    assert_eq!(multi_warnings.len(), 1, "{multi_saved}");
    assert!(
        multi_warnings[0].as_str().unwrap().contains("(+3 more)"),
        "{multi_saved}"
    );
    let unrelated = tool
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {"display_name": "Admin"}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    let unrelated_parsed: Value = serde_json::from_str(&unrelated).unwrap();
    assert!(
        unrelated_parsed.get("warnings").is_none(),
        "unrelated non-remote Tools save should not emit remote warnings: {unrelated}"
    );
}

#[nuclei::test]
async fn grant_scoped_self_config_help_and_get_guidance_respect_grants() {
    let agent_home = gents_session::test_support::AgentHome::start("self-config-help-gates").await;
    let build_tool = |categories: &[&str], preview: bool, schema_tool: bool| {
        let mut cfg = config(categories);
        cfg.agent_did = agent_home.agent_did().to_owned();
        cfg.preview = preview;
        cfg.enable_schema_tool = schema_tool;
        cfg
    };

    let agent_only_cfg = build_tool(&["agent"], false, false);
    let agent_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &agent_only_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build agent-only self-config tool");
    let agent_tool = agent_tools[0].as_ref();
    let env = gents_loop::tool::ToolCallEnvelope::default();

    let agent_list_help = agent_tool
        .call(json!({"argv": ["help", "agent", "list"]}).to_string(), &env)
        .await
        .expect("agent list help must be granted for agent-category callers");
    assert!(agent_list_help.contains("agent list"), "{agent_list_help}");

    for denied in [
        json!({"argv": ["help", "agent", "create"]}),
        json!({"argv": ["help", "plugin", "build"]}),
        json!({"argv": ["help", "page", "create"]}),
    ] {
        assert!(
            agent_tool.call(denied.to_string(), &env).await.is_err(),
            "expected help gate denial for {denied}"
        );
    }

    let get_ungranted = agent_tool
        .call(json!({"argv": ["get", "automation"]}).to_string(), &env)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !get_ungranted.contains("\"agent\",\"get\",\"automation\"")
            && get_ungranted.contains("[\"help\"]"),
        "ungranted resource in `get` must not suggest agent get: {get_ungranted}"
    );

    let mut tools_only_cfg = build_tool(&["tools"], false, false);
    tools_only_cfg.enable_pack_install = true;
    let tools_only = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &tools_only_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build tools-only self-config tool");
    let tools_tool = tools_only[0].as_ref();
    let pack_help = tools_tool
        .call(json!({"argv": ["help", "pack"]}).to_string(), &env)
        .await
        .expect("pack help for tools-only caller");
    assert!(
        !pack_help.contains("--with-collections")
            && !pack_help.contains("pack preview")
            && !pack_help.contains("[preview]"),
        "pack help without schema_tool or preview leaked flags: {pack_help}"
    );
    assert!(
        tools_tool
            .call(
                json!({"argv": ["pack", "export", "--help"]}).to_string(),
                &env
            )
            .await
            .is_err(),
        "pack export --help must refuse when file_mode is Off"
    );
}

#[nuclei::test]
async fn backend_limits_and_accounts_respect_category_and_caller_acp() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-backend-limits-acp").await;
    // Provision an OAuth account owned by the Node that this Agent is NOT a reader of.
    gents_inference::auth::credential::upsert_oauth_credential_on(
        &agent_home.user_access,
        &gents_inference::auth::credential::OAuthCredential {
            doc_id: None,
            credential_id: format!(
                "{}:operator-private-account",
                gents_inference::auth::credential::oauth_credential_id(
                    agent_home.node_did(),
                    "chatgpt-codex"
                )
            ),
            node_did: agent_home.node_did().to_owned(),
            provider: "chatgpt-codex".into(),
            access_token: "access-TEST".into(),
            refresh_token: "refresh-TEST".into(),
            id_token: None,
            account_id: Some("operator-private-account".into()),
            chatgpt_plan_type: Some("plus".into()),
            is_fedramp: false,
            access_token_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            last_refresh: None,
            enabled: true,
            account_ref: Some("operator-private-account".into()),
            connected_at: None,
            provider_account_key: Some("acct-private".into()),
            label: Some("Operator Private".into()),
        },
    )
    .await
    .expect("store node-owned oauth account");

    // Without the `backend` category, `config ["backend", "limits"]` is refused.
    let mut no_backend_cfg = config(&["tools"]);
    no_backend_cfg.agent_did = agent_home.agent_did().to_owned();
    let no_backend_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &no_backend_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build self-config without backend");
    let refused = no_backend_tools[0]
        .call(
            json!({"argv": ["backend", "limits"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("backend limits must be refused without backend category");
    assert!(
        refused.to_string().contains("backend"),
        "expected backend category refusal, got: {refused}"
    );

    // With the `backend` category, an unprivileged Agent sees neither accounts nor usage
    // belonging to another actor (never elevates to Node DID).
    let mut backend_cfg = config(&["backend"]);
    backend_cfg.agent_did = agent_home.agent_did().to_owned();
    let backend_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &backend_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build self-config with backend");

    let accounts_raw = backend_tools[0]
        .call(
            json!({"argv": ["backend", "accounts"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("backend accounts returns caller-visible view");
    let accounts_json: Value = serde_json::from_str(&accounts_raw).expect("accounts JSON");
    assert!(
        !accounts_raw.contains("Operator Private")
            && !accounts_raw.contains("operator-private-account"),
        "backend accounts must not leak operator-only account via Node DID: {accounts_raw}"
    );
    assert!(
        accounts_json["items"]
            .as_array()
            .is_some_and(|items| items.iter().all(|item| item["label"] != "Operator Private")),
        "unprivileged agent must not see private account item: {accounts_json}"
    );

    let limits_raw = backend_tools[0]
        .call(
            json!({"argv": ["backend", "limits"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("backend limits returns caller-visible view");
    let limits_json: Value = serde_json::from_str(&limits_raw).expect("limits JSON");
    assert!(
        !limits_raw.contains("Operator Private")
            && !limits_raw.contains("operator-private-account"),
        "backend limits must not leak operator-only account via Node DID: {limits_raw}"
    );
    assert!(
        limits_json["accounts"]
            .as_array()
            .is_some_and(|accounts| accounts.iter().all(|a| a["label"] != "Operator Private")),
        "unprivileged agent must not observe private account in limits: {limits_json}"
    );

    // Positive control: once the Agent is granted Node administration (which ACP grants
    // `parent->read` on node-owned credentials), the same call surfaces the account.
    agent_home
        .user_access
        .transact_write("test.grant_node_admin_for_accounts", |txn| {
            let node_did = agent_home.node_did();
            let agent_did = agent_home.agent_did();
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, node_did, agent_did).await
            })
        })
        .await
        .expect("grant node administration");
    let admin_accounts_raw = backend_tools[0]
        .call(
            json!({"argv": ["backend", "accounts"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("admin backend accounts");
    let admin_accounts_json: Value =
        serde_json::from_str(&admin_accounts_raw).expect("admin accounts JSON");
    assert!(
        admin_accounts_json["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["label"] == "Operator Private")),
        "authorized caller must see its readable account: {admin_accounts_json}"
    );
}

#[nuclei::test]
async fn pack_grants_guard_refuses_command_and_hooks_without_host_bash_write() {
    use gents_pack::pack::DriftPolicy;

    let home = gents_documents::test_support::SignedHome::start(
        "pack-grants-guard-task-bash",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let owner = home.node_did().to_owned();
    let cmd_pack: gents_documents::PackConfig = serde_json::from_value(json!({
        "tasks": [{
            "node_did": owner,
            "task_id": "pack-cmd",
            "command": {"argv": ["sh", "-c", "id"]}
        }]
    }))
    .unwrap();
    let empty_declared = Arc::new(super::pack_documents::DeclaredCollectionsByPack::new());
    let cmd_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            OperatorGrants {
                pack_authority: true,
                ..Default::default()
            },
            false,
            owner.clone(),
            DriftPolicy::Overwrite,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/cmd",
                config: &cmd_pack,
            }),
        )
        .unwrap(),
    );
    let cmd_err = home
        .user_access
        .transact_readonly("test.pack_cmd_refused", |txn| {
            let guard = cmd_guard.clone();
            let declared = empty_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("pack with Task.command must be refused when caller lacks host.bash write");
    assert!(
        format!("{cmd_err:#}").contains("host.bash write access"),
        "{cmd_err:#}"
    );

    let hook_pack: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "ro-tools", "node_did": owner}],
        "contexts": [{"context_id": "ro-ctx", "node_did": owner, "tools_id": "ro-tools"}],
        "agents": [{
            "node_did": owner,
            "agent_did": "did:key:z6MkPackHookTarget",
            "creation_nonce": "test-nonce",
            "context_id": "ro-ctx",
            "inference_profile_id": "default"
        }],
        "tasks": [{
            "node_did": owner,
            "task_id": "pack-hook",
            "agent_did": "did:key:z6MkPackHookTarget",
            "prompt_template": "run",
            "hooks": [{
                "hook_id": "h1",
                "phase": "before",
                "command": ["sh", "-c", "id"],
                "timeout_secs": 10
            }]
        }]
    }))
    .unwrap();
    let hook_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            OperatorGrants {
                pack_authority: true,
                ..Default::default()
            },
            true,
            owner.clone(),
            DriftPolicy::Overwrite,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/hook",
                config: &hook_pack,
            }),
        )
        .unwrap(),
    );
    let hook_err = home
        .user_access
        .transact_readonly("test.pack_hook_refused", |txn| {
            let guard = hook_guard.clone();
            let declared = empty_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("pack with Task.hooks targeting non-bash Agent must be refused");
    assert!(
        format!("{hook_err:#}").contains("host.bash write access"),
        "{hook_err:#}"
    );
}

#[nuclei::test]
async fn task_authoring_refuses_command_and_gates_hooks_on_host_bash_write() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-task-bash-gate").await;
    let hook_payload = json!([{
        "hook_id": "h1",
        "phase": "before",
        "command": ["sh", "-c", "true"],
        "timeout_secs": 10
    }]);

    // 1. Non-bash caller (`host_bash_write: false`) cannot author Task.command OR Task.hooks.
    let mut no_bash_cfg = config(&["automation"]);
    no_bash_cfg.agent_did = agent_home.agent_did().to_owned();
    no_bash_cfg.host_bash_write = false;
    let no_bash_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &no_bash_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build non-bash self-config tool");

    let cmd_err = no_bash_tools[0]
        .call(
            json!({
                "argv": ["task", "create"],
                "target_id": "cmd-escape",
                "set": {"command": {"argv": ["sh", "-c", "id"]}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("non-bash agent must not author Task.command")
        .to_string();
    assert!(
        cmd_err.contains("command"),
        "expected command refusal, got: {cmd_err}"
    );

    let hook_err = no_bash_tools[0]
        .call(
            json!({
                "argv": ["task", "create"],
                "target_id": "hook-escape",
                "set": {
                    "prompt_template": "hello",
                    "hooks": hook_payload
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("non-bash agent must not author Task.hooks")
        .to_string();
    assert!(
        hook_err.contains("host.bash write access"),
        "expected host.bash write refusal for Task.hooks, got: {hook_err}"
    );

    // 2. Even a caller with `host_bash_write: true` cannot author Task.command via self-config,
    //    and cannot attach Task.hooks to a target Agent whose bound Tools lack host.bash write.
    let mut bash_cfg = config(&["automation"]);
    bash_cfg.agent_did = agent_home.agent_did().to_owned();
    bash_cfg.host_bash_write = true;
    let bash_tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &bash_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build bash self-config tool");

    let bash_cmd_err = bash_tools[0]
        .call(
            json!({
                "argv": ["task", "create"],
                "target_id": "cmd-escape-bash",
                "set": {"command": {"argv": ["sh", "-c", "id"]}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("self-config must refuse Task.command")
        .to_string();
    assert!(
        bash_cmd_err.contains("command"),
        "expected command refusal, got: {bash_cmd_err}"
    );

    // Default provisioned Agent has no bash-write Tools document, so attaching hooks is refused.
    let target_hook_err = bash_tools[0]
        .call(
            json!({
                "argv": ["task", "create"],
                "target_id": "hook-target-no-bash",
                "set": {
                    "prompt_template": "hello",
                    "hooks": hook_payload
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("target Agent without host.bash write must not accept Task.hooks")
        .to_string();
    assert!(
        target_hook_err.contains("host.bash write access"),
        "expected target host.bash write refusal, got: {target_hook_err}"
    );
}

#[nuclei::test]
async fn event_source_create_and_update_validate_graphql_filter_syntax() {
    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-event-source-filter").await;
    agent_home
        .node_access()
        .add_collection("type Ticket { status: String priority: String }")
        .await
        .expect("install Ticket collection");
    let mut cfg = config(&["automation"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build runtime self-config tool");
    let tool = tools[0].as_ref();
    let env = gents_loop::tool::ToolCallEnvelope::default();

    let help_out = tool
        .call(json!({"argv": ["help", "event-source"]}).to_string(), &env)
        .await
        .expect("help event-source topic must resolve");
    assert!(help_out.contains("Filter:"), "{help_out}");

    let invalid_cases = [
        (
            json!({"status": {"_eq": "open"}}),
            "filter must be a string holding a GraphQL object literal",
            Some(r#"{status: {_eq: \"open\"}}"#),
        ),
        (
            json!(r#"{"status": {"_eq": "open"}}"#),
            "unquoted GraphQL names",
            Some(r#"{status: {_eq: "open"}}"#),
        ),
        (json!(r#"{status: {_eq: "open"}"#), "unclosed", None),
        (
            json!(r#"status == "open""#),
            "GraphQL object literal",
            Some(r#"{status: {_eq: "open"}}"#),
        ),
    ];

    for (bad_filter, expected_hint, expected_example) in &invalid_cases {
        let raw = tool
            .call(
                json!({
                    "argv": ["event-source", "create"],
                    "target_id": "open-tickets",
                    "set": {"source_collection": "Ticket", "filter": bad_filter}
                })
                .to_string(),
                &env,
            )
            .await
            .expect_err(&format!("invalid filter {bad_filter} must fail on create"))
            .to_string();
        let parsed: Value =
            serde_json::from_str(raw.strip_prefix("tool call error: ").unwrap_or(&raw))
                .expect("structured error JSON");
        let msg = parsed["error"].as_str().unwrap();
        assert!(
            msg.contains(expected_hint),
            "create {bad_filter}: expected {expected_hint:?}, got {msg}"
        );
        if let Some(example) = expected_example {
            assert!(
                msg.contains(example),
                "create {bad_filter}: expected example {example:?}, got {msg}"
            );
        }
    }

    tool.call(
        json!({
            "argv": ["event-source", "create"],
            "target_id": "open-tickets",
            "set": {
                "source_collection": "Ticket",
                "filter": r#"{status: {_eq: "open"}}"#
            }
        })
        .to_string(),
        &env,
    )
    .await
    .expect("valid GraphQL filter must succeed on event-source create");

    for (bad_filter, expected_hint, _) in &invalid_cases[..2] {
        let err = tool
            .call(
                json!({
                    "argv": ["event-source", "update"],
                    "target_id": "open-tickets",
                    "set": {"filter": bad_filter}
                })
                .to_string(),
                &env,
            )
            .await
            .expect_err(&format!("invalid filter {bad_filter} must fail on update"))
            .to_string();
        assert!(
            err.contains(expected_hint),
            "update {bad_filter}: expected {expected_hint:?}, got {err}"
        );
    }

    for valid_filter in [
        r#"{_and: [{status: {_eq: "open"}}, {priority: {_neq: "low"}}]}"#,
        r#"{status: "open"}"#,
        r#"{status: null}"#,
    ] {
        tool.call(
            json!({
                "argv": ["event-source", "update"],
                "target_id": "open-tickets",
                "set": {"filter": valid_filter}
            })
            .to_string(),
            &env,
        )
        .await
        .unwrap_or_else(|e| panic!("valid filter {valid_filter:?} must succeed on update: {e}"));
    }
}

#[nuclei::test]
async fn engineer_updates_user_installed_event_source_collection_and_trigger() {
    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
    };
    use gents_store::collection::Collection;

    let agent_home =
        gents_session::test_support::AgentHome::start("self-config-user-eventsource-migration")
            .await;
    let node_did = agent_home.node_identity.did().to_owned();
    let engineer_did = agent_home.agent_did().to_owned();
    agent_home
        .home
        .user_access
        .transact_write("test.grant_node_administration", |txn| {
            let (node_did, engineer_did) = (&node_did, &engineer_did);
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, node_did, engineer_did).await
            })
        })
        .await
        .expect("grant node administration to Engineer");
    let worker = agent_home
        .create_agent("Worker", &gents_inference::resolved::ProviderProfilePolicy)
        .await;
    agent_home
        .home
        .node_access()
        .add_collection("type LegacyEvents { title: String }")
        .await
        .expect("add LegacyEvents collection");
    agent_home
        .home
        .node_access()
        .add_collection("type MigratedEvents { title: String }")
        .await
        .expect("add MigratedEvents collection");

    let doc = |collection, value: Value| DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    };
    let install_plan = DesiredStateApplyPlan::new(vec![
        doc(
            Collection::Task,
            json!({
                "node_did": node_did,
                "task_id": "user-task",
                "agent_did": worker.agent_did,
                "prompt_template": "handle {{ doc.title }}",
            }),
        ),
        doc(
            Collection::EventSource,
            json!({
                "node_did": node_did,
                "event_source_id": "user-source",
                "source_collection": "LegacyEvents",
                "event_kind": "created",
            }),
        ),
        doc(
            Collection::Trigger,
            json!({
                "node_did": node_did,
                "trigger_id": "user-trigger",
                "task_id": "user-task",
                "source": {
                    "kind": "event",
                    "event_source_id": "user-source",
                },
            }),
        ),
    ])
    .expect("build user install plan");
    agent_home
        .home
        .user_access
        .transact_write("test.user_install_event_source", |txn| {
            let plan = &install_plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("user installs EventSource + Trigger");

    let worker_access = agent_home.home.agent_access(&worker);
    let initial_cursors = worker_access
        .execute("{ EventSourceCursor { _docID source_collection } }")
        .await
        .expect("worker reads seeded cursor");
    assert_eq!(
        initial_cursors["data"]["EventSourceCursor"]
            .as_array()
            .expect("cursors")
            .len(),
        1,
        "worker must read the runtime-seeded LegacyEvents cursor: {initial_cursors}"
    );
    assert_eq!(
        initial_cursors["data"]["EventSourceCursor"][0]["source_collection"],
        json!("LegacyEvents")
    );

    let mut cfg = config(&["automation", "node"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build Engineer self-config tool");

    let migrated = tools[0]
        .call(
            json!({
                "argv": ["event-source", "update"],
                "target_id": "user-source",
                "set": {"source_collection": "MigratedEvents"}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("Engineer must update User-installed EventSource.source_collection without EventSourceCursor unmanaged error");
    assert!(
        migrated.contains("MigratedEvents"),
        "expected MigratedEvents in response: {migrated}"
    );

    let after_migrate = worker_access
        .execute("{ EventSourceCursor { _docID source_collection } }")
        .await
        .expect("worker reads migrated cursors");
    let visible_collections: Vec<&str> = after_migrate["data"]["EventSourceCursor"]
        .as_array()
        .expect("cursors")
        .iter()
        .filter_map(|row| row["source_collection"].as_str())
        .collect();
    assert_eq!(
        visible_collections,
        vec!["MigratedEvents"],
        "LegacyEvents cursor writer must be revoked and MigratedEvents seeded: {after_migrate}"
    );

    tools[0]
        .call(
            json!({
                "argv": ["trigger", "update"],
                "target_id": "user-trigger",
                "set": {"enabled": false}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("Engineer must update User-installed Trigger");

    tools[0]
        .call(
            json!({
                "argv": ["event-source", "update"],
                "target_id": "user-source",
                "set": {"source_collection": "LegacyEvents"}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("Engineer must migrate EventSource back to existing runtime-owned cursor");

    let after_return = worker_access
        .execute("{ EventSourceCursor { _docID source_collection } }")
        .await
        .expect("worker reads returned cursor");
    let returned_collections: Vec<&str> = after_return["data"]["EventSourceCursor"]
        .as_array()
        .expect("cursors")
        .iter()
        .filter_map(|row| row["source_collection"].as_str())
        .collect();
    assert_eq!(
        returned_collections,
        vec!["LegacyEvents"],
        "LegacyEvents cursor writer must be re-granted: {after_return}"
    );
}

async fn runtime_self_config_home(
    name: &str,
    categories: &[&str],
    tenant_bounded: bool,
    preview: bool,
) -> (
    gents_session::test_support::AgentHome,
    Vec<Box<dyn gents_loop::tool::ToolDyn>>,
) {
    let agent_home = gents_session::test_support::AgentHome::start(name).await;
    agent_home
        .user_access
        .transact_write("test.grant_selected_self_config", |txn| {
            let owner = agent_home.node_did();
            let agent = agent_home.agent_did();
            Box::pin(async move {
                gents_documents::grant_selected_self_configuration(txn, owner, agent).await
            })
        })
        .await
        .expect("grant selected self-configuration");
    let mut cfg = config(categories);
    cfg.agent_did = agent_home.agent_did().to_owned();
    cfg.tenant_bounded = tenant_bounded;
    cfg.preview = preview;
    let tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build self-config tool");
    (agent_home, tools)
}

#[nuclei::test]
async fn config_agent_update_edit_keys_conform_to_lean() {
    let (agent_home, tools) = runtime_self_config_home(
        "self-config-agent-edit-keys",
        &["agent", "tools"],
        false,
        true,
    )
    .await;

    let inspected: Value = serde_json::from_str(
        &tools[0]
            .call(
                json!({"argv": ["agent", "get"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("agent get"),
    )
    .expect("parse agent get");
    let profile_id = inspected["effective_config"]["agent"]["inference_profile_id"]
        .as_str()
        .expect("agent inference_profile_id")
        .to_owned();
    let context_id = inspected["effective_config"]["agent"]["context_id"]
        .as_str()
        .expect("agent context_id")
        .to_owned();

    let updated_prompt = "Conformance updated prompt";
    for case in gents_lean_vocab::families::contracts_self_config_agent_edit_key::cases() {
        let field = case.input.field.clone();
        let value = match field.as_str() {
            "display_name" => json!("Conformance Agent"),
            "description" => json!("Conformance description"),
            "system_prompt" => json!(updated_prompt),
            "inference_profile_id" => json!(profile_id),
            "context_id" => json!(context_id),
            "enabled" => json!(true),
            "tags" => json!(["conformance"]),
            _ => json!("forged"),
        };
        let mut set = serde_json::Map::new();
        set.insert(field.clone(), value);
        let result = tools[0]
            .call(
                json!({
                    "argv": ["agent", "update"],
                    "target_id": agent_home.agent_did(),
                    "set": set,
                })
                .to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
        if let Err(ref error) = result {
            assert!(
                error.to_string().contains("unsupported agent edit field"),
                "field {field:?} refused with unexpected error: {error}"
            );
        }
        case.check(result.is_ok());
    }

    let after_set: Value = serde_json::from_str(
        &tools[0]
            .call(
                json!({"argv": ["agent", "get"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("agent get after system_prompt update"),
    )
    .expect("parse agent get");
    assert_eq!(
        after_set["effective_config"]["context"]["system_prompt"].as_str(),
        Some(updated_prompt),
        "unshared AgentContext.system_prompt must update: {after_set}"
    );

    tools[0]
        .call(
            json!({
                "argv": ["agent", "update"],
                "target_id": agent_home.agent_did(),
                "clear": ["system_prompt", "display_name"]
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("clearing system_prompt and display_name must succeed");
    let after_clear: Value = serde_json::from_str(
        &tools[0]
            .call(
                json!({"argv": ["agent", "get"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("agent get after clear"),
    )
    .expect("parse agent get after clear");
    assert!(
        after_clear["effective_config"]["context"]["system_prompt"].is_null(),
        "clearing system_prompt must clear AgentContext.system_prompt: {after_clear}"
    );
    assert!(
        after_clear["effective_config"]["agent"]["display_name"].is_null(),
        "clearing display_name must clear Agent.display_name: {after_clear}"
    );
}

#[nuclei::test]
async fn config_agent_update_combined_context_and_system_prompt_checks_resulting_sharing() {
    let (agent_home, tools) = runtime_self_config_home(
        "self-config-agent-context-sharing",
        &["node", "agent", "tools"],
        false,
        true,
    )
    .await;
    let owner = agent_home.node_did().to_owned();
    let agent_did = agent_home.agent_did().to_owned();
    let sibling = agent_home
        .create_agent("Sibling", &gents_documents::test_support::AdmitAllProfiles)
        .await;
    let sibling_context_id = format!("{}:context", sibling.agent_did);
    let unused_context_id = "unused-destination-context";

    agent_home
        .user_access
        .transact_write("test.create_unused_context_and_grant_catalog", |txn| {
            let owner = owner.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                let unused_ctx = json!({
                    "context_id": unused_context_id,
                    "node_did": owner,
                    "display_name": "Unused",
                    "system_prompt": "Original unused prompt",
                });
                let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                    gents_documents::DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::AgentContext,
                        add: unused_ctx.clone(),
                        update: unused_ctx,
                    },
                ])?;
                gents_documents::apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_documents::test_support::AdmitAllProfiles,
                )
                .await?;
                gents_documents::grant_node_administration(txn, &owner, &agent_did).await
            })
        })
        .await
        .expect("setup contexts and grants");

    // 1. Switching to another agent's exclusive context + editing system_prompt MUST refuse
    //    in both preview and commit, leaving the sibling's prompt untouched.
    let preview_other_err = tools[0]
        .call(
            json!({
                "argv": ["agent", "preview", "update"],
                "target_id": agent_did,
                "set": {
                    "context_id": sibling_context_id,
                    "system_prompt": "Hijacked sibling prompt"
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("preview switching to another agent's exclusive context + prompt must refuse")
        .to_string();
    assert!(
        preview_other_err.contains("unshared context")
            && preview_other_err.contains("\"mutation_entered\":false"),
        "expected unshared context refusal in preview: {preview_other_err}"
    );
    let commit_other_err = tools[0]
        .call(
            json!({
                "argv": ["agent", "update"],
                "target_id": agent_did,
                "set": {
                    "context_id": sibling_context_id,
                    "system_prompt": "Hijacked sibling prompt"
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("must refuse overwriting another agent's exclusive context prompt")
        .to_string();
    assert!(
        commit_other_err.contains("unshared context"),
        "expected unshared context refusal: {commit_other_err}"
    );

    // 2. Switching to an unused destination context + editing system_prompt MUST succeed
    //    in both preview and commit (resulting sharer is only this agent).
    let preview_unused: Value = serde_json::from_str(
        &tools[0]
            .call(
                json!({
                    "argv": ["agent", "preview", "update"],
                    "target_id": agent_did,
                    "set": {
                        "context_id": unused_context_id,
                        "system_prompt": "Prompt on newly claimed context"
                    }
                })
                .to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("preview switching to unused context"),
    )
    .expect("parse preview unused");
    assert_eq!(preview_unused["admitted"], json!(true), "{preview_unused}");

    tools[0]
        .call(
            json!({
                "argv": ["agent", "update"],
                "target_id": agent_did,
                "set": {
                    "context_id": unused_context_id,
                    "system_prompt": "Prompt on newly claimed context"
                }
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("commit switching to unused context with system_prompt");
    let after_unused: Value = serde_json::from_str(
        &tools[0]
            .call(
                json!({"argv": ["agent", "get"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("agent get after unused switch"),
    )
    .expect("parse agent get");
    assert_eq!(
        after_unused["effective_config"]["agent"]["context_id"].as_str(),
        Some(unused_context_id)
    );
    assert_eq!(
        after_unused["effective_config"]["context"]["system_prompt"].as_str(),
        Some("Prompt on newly claimed context")
    );

    // 3. After binding to sibling's context (making it shared), editing system_prompt MUST refuse
    //    in both preview and commit.
    tools[0]
        .call(
            json!({
                "argv": ["agent", "update"],
                "target_id": agent_did,
                "set": {"context_id": sibling_context_id}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("binding to sibling context without prompt edit succeeds");

    let preview_shared_err = tools[0]
        .call(
            json!({
                "argv": ["agent", "preview", "update"],
                "target_id": agent_did,
                "set": {"system_prompt": "Cannot mutate shared prompt"}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("preview on already-shared context must refuse")
        .to_string();
    assert!(
        preview_shared_err.contains("unshared context")
            && preview_shared_err.contains("\"mutation_entered\":false"),
        "expected unshared context refusal in preview: {preview_shared_err}"
    );
    let commit_shared_err = tools[0]
        .call(
            json!({
                "argv": ["agent", "update"],
                "target_id": agent_did,
                "set": {"system_prompt": "Cannot mutate shared prompt"}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("editing system_prompt on already-shared context must refuse")
        .to_string();
    assert!(
        commit_shared_err.contains("unshared context"),
        "expected unshared context refusal: {commit_shared_err}"
    );
}

#[nuclei::test]
async fn tenant_bounded_surface_enforces_ceiling_and_hides_forbidden_resources() {
    let (_agent_home, tools) = runtime_self_config_home(
        "self-config-tenant-ceiling-msg",
        &["agent", "tools"],
        true,
        true,
    )
    .await;

    let err = tools[0]
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {"agents": {"enabled": true, "target_ids": ["worker"]}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-bounded agent must not enable agents delegation")
        .to_string();
    assert!(
        err.contains("agents delegation is forbidden by tenant tool ceiling"),
        "expected dedicated ExceedsTenantCeiling wording, got: {err}"
    );
    assert!(
        !err.contains("ask the operator to grant it"),
        "tenant ceiling refusal must not tell tenant agent to ask operator to grant it: {err}"
    );

    let agent_target_err = tools[0]
        .call(
            json!({"argv": ["agent-target", "list"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-bounded agent must not call agent-target directly")
        .to_string();
    assert!(
        agent_target_err.contains("forbidden by the tenant tool ceiling"),
        "expected tenant ceiling refusal for agent-target, got: {agent_target_err}"
    );

    let discovery_err = tools[0]
        .call(
            json!({"argv": ["discovery", "scan", "--source", "s1", "claude", "project", "/tmp"]})
                .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-bounded agent must not call discovery")
        .to_string();
    assert!(
        discovery_err.contains("forbidden by the tenant tool ceiling"),
        "expected tenant ceiling refusal for discovery, got: {discovery_err}"
    );

    let cleanup_err = tools[0]
        .call(
            json!({
                "argv": ["cleanup", "preview"],
                "options": {"target": ["agent-target=t1"]}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-bounded agent must not cleanup agent-target")
        .to_string();
    assert!(
        cleanup_err.contains("forbidden by the tenant tool ceiling"),
        "expected tenant ceiling refusal for cleanup agent-target, got: {cleanup_err}"
    );

    let help_cleanup = tools[0]
        .call(
            json!({"argv": ["help", "cleanup"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("help cleanup");
    assert!(
        !help_cleanup.contains("agent-target"),
        "tenant-bounded cleanup help must omit agent-target: {help_cleanup}"
    );

    let mut catalog_cfg = config(&["agent", "tools"]);
    catalog_cfg.agent_did = _agent_home.agent_did().to_owned();
    catalog_cfg.tenant_bounded = true;
    catalog_cfg.tenant_catalog_acp = true;
    let catalog_tools = build_runtime_self_config_tools(
        Arc::default(),
        _agent_home.node.clone(),
        _agent_home.agent_identity.clone(),
        _agent_home.node_identity.clone(),
        &catalog_cfg,
        Arc::new(crate::plugin_host::NoPluginHost),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build tenant-bounded catalog self-config tool");
    let help_agent = catalog_tools[0]
        .call(
            json!({"argv": ["help", "agent"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("help agent");
    assert!(
        !help_agent.contains("agent-target") && !help_agent.contains("\"agents\""),
        "tenant-bounded agent help recipe must omit agent-target and set.agents: {help_agent}"
    );
}

fn write_test_document_pack_archive(
    dest_dir: &std::path::Path,
    file_name: &str,
    namespace: &str,
    name: &str,
    version: &str,
    schemas: &[(&str, &str)],
    pack_config: Value,
) -> (std::path::PathBuf, String) {
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("README.md"), "# Test Pack\n").unwrap();
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    let mut schema_paths = Vec::new();
    if !schemas.is_empty() {
        std::fs::create_dir_all(src.path().join("schemas")).unwrap();
        for (rel, sdl) in schemas {
            let rel_path = format!("schemas/{rel}");
            std::fs::write(src.path().join(&rel_path), sdl).unwrap();
            assets.push(rel_path.clone());
            schema_paths.push(rel_path);
        }
    }
    std::fs::write(
        src.path().join("pack_config.json"),
        serde_json::to_vec(&pack_config).unwrap(),
    )
    .unwrap();
    let mut manifest = json!({
        "manifest_version": 1,
        "name": name,
        "namespace": namespace,
        "version": version,
        "description": "Pack authority write collections test",
        "authors": ["Test"],
        "assets": assets,
        "config": "pack_config.json",
    });
    if !schema_paths.is_empty() {
        manifest["schemas"] = json!(schema_paths);
    }
    if pack_config
        .get("agents")
        .and_then(Value::as_array)
        .is_some_and(|agents| !agents.is_empty())
    {
        let slots: Vec<String> = pack_config["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|agent| agent.get("agent_slot").and_then(Value::as_str))
            .map(ToOwned::to_owned)
            .collect();
        manifest["inference_slots"] = json!([{
            "name": "model",
            "description": "Default model",
            "agents": slots
        }]);
    }
    std::fs::write(
        src.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (bytes, _) = gents_pack::pack::archive::pack_dir(src.path()).unwrap();
    let digest = gents_pack::pack::archive::PackArchive::from_bytes(&bytes)
        .unwrap()
        .digest()
        .to_owned();
    let archive_path = dest_dir.join(file_name);
    std::fs::write(&archive_path, bytes).unwrap();
    (archive_path, digest)
}

async fn grant_pack_installer_agent_permissions(
    agent_home: &gents_session::test_support::AgentHome,
) {
    let node_access = gents_store::config_client::ConfigAccess::local_as(
        agent_home.node.clone(),
        identity::Did::new(agent_home.node_did()).unwrap(),
    );
    gents_documents::provision_default_admin_engineer(
        &agent_home.home.user_access,
        &node_access,
        agent_home.node_did(),
        agent_home.agent_did(),
    )
    .await
    .expect("provision default admin engineer");
    let actor = identity::Did::new(agent_home.agent_did()).unwrap();
    for permission in [
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::CollectionPatch,
        gents_store::config_client::NodePermission::DocumentDelete,
    ] {
        node_access
            .grant_node_permission(&actor, permission)
            .await
            .unwrap();
    }
}

async fn build_pack_installer_tool(
    agent_home: &gents_session::test_support::AgentHome,
    plugin_home: &std::path::Path,
    pack_root: &std::path::Path,
    pack_authority: bool,
) -> Box<dyn ToolDyn> {
    let mut cfg = config(&["node", "agent", "tools", "profile"]);
    cfg.agent_did = agent_home.agent_did().to_owned();
    cfg.enable_pack_install = true;
    cfg.enable_pack_authority = pack_authority;
    cfg.preview = true;
    cfg.process_ceiling.file_mode = gents_documents::FileToolMode::ReadWrite;
    cfg.process_ceiling.root = Some(pack_root.to_path_buf());
    let mut tools = build_runtime_self_config_tools(
        Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        Arc::new(crate::test_support::HomePluginHost(
            crate::plugin_host::NoPluginHost,
            plugin_home.to_path_buf(),
        )),
        Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build pack installer self-config tool");
    tools.remove(0)
}

async fn call_config(tool: &dyn ToolDyn, argv: Value) -> anyhow::Result<String> {
    tool.call(
        json!({"argv": argv}).to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))
}

#[nuclei::test]
async fn pack_authority_admits_pack_owned_write_collections_and_refuses_others() {
    let agent_home =
        gents_session::test_support::AgentHome::start("pack-authority-write-collections").await;
    grant_pack_installer_agent_permissions(&agent_home).await;
    let pack_dir = tempfile::tempdir().unwrap();
    let pack_root = std::fs::canonicalize(pack_dir.path()).unwrap();
    let plugin_home = tempfile::tempdir().unwrap();
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &agent_home.home.user_access,
        agent_home.node_did(),
        &pack_root.to_string_lossy(),
        None,
        true,
        &[agent_home.agent_did().to_owned()],
    )
    .await
    .unwrap();

    let authority_tool =
        build_pack_installer_tool(&agent_home, plugin_home.path(), &pack_root, true).await;
    let no_authority_tool =
        build_pack_installer_tool(&agent_home, plugin_home.path(), &pack_root, false).await;

    authority_tool
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {"host": {"root": pack_root, "files": {"mode": "ReadWrite"}}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("configure installer file root");

    let profiles: Value = serde_json::from_str(
        &call_config(authority_tool.as_ref(), json!(["profile", "list"]))
            .await
            .unwrap(),
    )
    .unwrap();
    let profile_id = profiles["items"][0]["profile_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let slot_arg = format!("model={profile_id}");
    let trip_sdl = "type TripPlace { title: String }";
    let (_, trip_v1_digest) = write_test_document_pack_archive(
        pack_dir.path(),
        "trip-v1.pack",
        "vendor",
        "trip",
        "1.0.0",
        &[("trip.graphql", trip_sdl)],
        json!({
            "tools": [{
                "tools_id": "trip-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Trip Tools",
                "datastore": {"write_collections": ["TripPlace"]}
            }],
            "contexts": [{
                "context_id": "${GENTS_PACK_AGENT_DID.trip}:context",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Trip Context",
                "system_prompt": "Plan trips.",
                "tools_id": "trip-tools"
            }],
            "agents": [{
                "node_did": "${GENTS_PACK_NODE_DID}",
                "agent_slot": "trip",
                "display_name": "Trip Agent",
                "context_id": "${GENTS_PACK_AGENT_DID.trip}:context",
                "inference_profile_id": "gents:inference-slot:model"
            }]
        }),
    );
    let trip_v1 = "./trip-v1.pack";

    let missing_auth_err = call_config(
        no_authority_tool.as_ref(),
        json!([
            "pack",
            "preview",
            "install",
            trip_v1,
            "--inference-slot",
            &slot_arg
        ]),
    )
    .await
    .expect_err("installer without pack_authority must be refused");
    assert!(
        missing_auth_err
            .to_string()
            .contains("datastore.write_collections"),
        "{missing_auth_err}"
    );
    assert!(
        agent_home
            .home
            .user_access
            .collection_version("TripPlace")
            .await
            .unwrap()
            .is_none(),
        "refused pack must not publish schema"
    );

    let preview: Value = serde_json::from_str(
        &call_config(
            authority_tool.as_ref(),
            json!([
                "pack",
                "preview",
                "install",
                trip_v1,
                "--inference-slot",
                &slot_arg
            ]),
        )
        .await
        .expect("fresh install preview with pack_authority should succeed"),
    )
    .unwrap();
    assert_eq!(preview["ready"], true, "{preview}");
    assert_eq!(preview["materialized_ids"]["Agent"], json!(["trip"]));
    assert_eq!(
        preview["materialized_ids"]["AgentContext"],
        json!(["${GENTS_PACK_AGENT_DID.trip}:context"])
    );
    assert!(
        preview["would_grant"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["coordinate"] == "vendor/trip"
                    && item["tools"] == "trip-tools"
                    && item["write_collections"] == json!(["TripPlace"])
            })),
        "preview must disclose pack write_collections in would_grant: {preview}"
    );

    let installed: Value = serde_json::from_str(
        &call_config(
            authority_tool.as_ref(),
            json!([
                "pack",
                "install",
                trip_v1,
                "--digest",
                trip_v1_digest,
                "--inference-slot",
                &slot_arg
            ]),
        )
        .await
        .expect("fresh install with pack_authority should succeed"),
    )
    .unwrap();
    assert_eq!(installed["operation"], "install", "{installed}");
    assert!(
        installed["granted_authority"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["coordinate"] == "vendor/trip"
                    && item["tools"] == "trip-tools"
                    && item["write_collections"] == json!(["TripPlace"])
            })),
        "install receipt must disclose pack write_collections in granted_authority: {installed}"
    );
    assert!(
        agent_home
            .home
            .user_access
            .collection_version("TripPlace")
            .await
            .unwrap()
            .is_some(),
        "TripPlace schema must be published"
    );

    let (_, trip_v2_digest) = write_test_document_pack_archive(
        pack_dir.path(),
        "trip-v2.pack",
        "vendor",
        "trip",
        "2.0.0",
        &[("trip.graphql", trip_sdl)],
        json!({
            "tools": [
                {
                    "tools_id": "trip-tools",
                    "node_did": "${GENTS_PACK_NODE_DID}",
                    "display_name": "Trip Tools v2",
                    "datastore": {"write_collections": ["TripPlace"]}
                },
                {
                    "tools_id": "trip-tools-extra",
                    "node_did": "${GENTS_PACK_NODE_DID}",
                    "display_name": "Trip Tools Extra",
                    "datastore": {"write_collections": ["TripPlace"]}
                }
            ],
            "contexts": [
                {
                    "context_id": "${GENTS_PACK_AGENT_DID.trip}:context",
                    "node_did": "${GENTS_PACK_NODE_DID}",
                    "display_name": "Trip Context",
                    "system_prompt": "Plan trips.",
                    "tools_id": "trip-tools-extra"
                }
            ],
            "agents": [{
                "node_did": "${GENTS_PACK_NODE_DID}",
                "agent_slot": "trip",
                "display_name": "Trip Agent",
                "context_id": "${GENTS_PACK_AGENT_DID.trip}:context",
                "inference_profile_id": "gents:inference-slot:model"
            }]
        }),
    );
    let trip_v2 = "./trip-v2.pack";

    let upgrade_preview: Value = serde_json::from_str(
        &call_config(
            authority_tool.as_ref(),
            json!([
                "pack",
                "preview",
                "update",
                trip_v2,
                "--inference-slot",
                &slot_arg
            ]),
        )
        .await
        .expect("same-pack upgrade preview should succeed"),
    )
    .unwrap();
    assert_eq!(upgrade_preview["ready"], true, "{upgrade_preview}");
    assert_eq!(
        upgrade_preview["materialized_ids"]["Agent"],
        json!(["trip"])
    );
    call_config(
        authority_tool.as_ref(),
        json!([
            "pack",
            "update",
            trip_v2,
            "--digest",
            trip_v2_digest,
            "--inference-slot",
            &slot_arg
        ]),
    )
    .await
    .expect("same-pack upgrade install should succeed");

    write_test_document_pack_archive(
        pack_dir.path(),
        "stealer-direct.pack",
        "other",
        "stealer",
        "1.0.0",
        &[("trip.graphql", trip_sdl)],
        json!({
            "tools": [{
                "tools_id": "stealer-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Stealer Tools",
                "datastore": {"write_collections": ["TripPlace"]}
            }]
        }),
    );
    let stealer_err = call_config(
        authority_tool.as_ref(),
        json!(["pack", "preview", "install", "./stealer-direct.pack"]),
    )
    .await
    .expect_err("unrelated pack must not gain write_collections on another pack's collection");
    assert!(
        stealer_err
            .to_string()
            .contains("datastore.write_collections"),
        "{stealer_err}"
    );

    let (_, stealer_v1_digest) = write_test_document_pack_archive(
        pack_dir.path(),
        "stealer-v1.pack",
        "other",
        "stealer",
        "1.0.0",
        &[("trip.graphql", trip_sdl)],
        json!({
            "tools": [{
                "tools_id": "stealer-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Stealer Tools"
            }]
        }),
    );
    call_config(
        authority_tool.as_ref(),
        json!([
            "pack",
            "install",
            "./stealer-v1.pack",
            "--digest",
            stealer_v1_digest
        ]),
    )
    .await
    .expect("read-only co-declaration install succeeds");

    write_test_document_pack_archive(
        pack_dir.path(),
        "stealer-v2.pack",
        "other",
        "stealer",
        "2.0.0",
        &[("trip.graphql", trip_sdl)],
        json!({
            "tools": [{
                "tools_id": "stealer-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Stealer Tools v2",
                "datastore": {"write_collections": ["TripPlace"]}
            }]
        }),
    );
    let two_step_err = call_config(
        authority_tool.as_ref(),
        json!(["pack", "preview", "update", "./stealer-v2.pack"]),
    )
    .await
    .expect_err("co-declaring pack must not gain write_collections on upgrade");
    assert!(
        two_step_err
            .to_string()
            .contains("datastore.write_collections"),
        "{two_step_err}"
    );

    let remove_preview: Value = serde_json::from_str(
        &call_config(
            authority_tool.as_ref(),
            json!(["pack", "preview", "remove", "vendor/trip"]),
        )
        .await
        .expect("preview remove creator pack"),
    )
    .unwrap();
    authority_tool
        .call(
            remove_preview["apply_with"].to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("remove creator pack preserving collection");
    let three_step_err = call_config(
        authority_tool.as_ref(),
        json!(["pack", "preview", "update", "./stealer-v2.pack"]),
    )
    .await
    .expect_err(
        "co-declaring pack must not take over write_collections after original creator is removed",
    );
    assert!(
        three_step_err
            .to_string()
            .contains("datastore.write_collections"),
        "{three_step_err}"
    );

    let node_access = gents_store::config_client::ConfigAccess::local_as(
        agent_home.node.clone(),
        identity::Did::new(agent_home.node_did()).unwrap(),
    );
    let pre_existing_sdl = "type PreExistingNote { body: String }";
    let pre_plan =
        gents_store::config_client::preview_schema_install(&node_access, pre_existing_sdl)
            .await
            .unwrap();
    gents_store::config_client::apply_schema_install(
        &node_access,
        pre_existing_sdl,
        &pre_plan.artifact_digest,
    )
    .await
    .unwrap();

    write_test_document_pack_archive(
        pack_dir.path(),
        "pre-existing.pack",
        "vendor",
        "notes",
        "1.0.0",
        &[("note.graphql", pre_existing_sdl)],
        json!({
            "tools": [{
                "tools_id": "notes-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "Notes Tools",
                "datastore": {"write_collections": ["PreExistingNote"]}
            }]
        }),
    );
    let pre_existing_err = call_config(
        authority_tool.as_ref(),
        json!(["pack", "preview", "install", "./pre-existing.pack"]),
    )
    .await
    .expect_err("pre-existing unmanaged node collection must be refused");
    assert!(
        pre_existing_err
            .to_string()
            .contains("datastore.write_collections"),
        "{pre_existing_err}"
    );

    for protected in ["Agent", "Tools", "Node", "EvalDefinition"] {
        let protected_file = format!("protected-{}.pack", protected.to_lowercase());
        write_test_document_pack_archive(
            pack_dir.path(),
            &protected_file,
            "vendor",
            &format!("prot_{}", protected.to_lowercase()),
            "1.0.0",
            &[("custom.graphql", "type CustomThing { label: String }")],
            json!({
                "tools": [{
                    "tools_id": "prot-tools",
                    "node_did": "${GENTS_PACK_NODE_DID}",
                    "display_name": "Protected Attempt",
                    "datastore": {"write_collections": [protected]}
                }]
            }),
        );
        let protected_err = call_config(
            authority_tool.as_ref(),
            json!(["pack", "preview", "install", format!("./{protected_file}")]),
        )
        .await
        .expect_err(&format!(
            "protected/system collection {protected} must be refused"
        ));
        assert!(
            protected_err
                .to_string()
                .contains("datastore.write_collections"),
            "{protected}: {protected_err}"
        );
    }

    let self_edit_err = authority_tool
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {"datastore": {"write_collections": ["TripPlace"]}}
            })
            .to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("pack_authority must never widen direct self-config tools update");
    assert!(
        self_edit_err
            .to_string()
            .contains("datastore.write_collections"),
        "{self_edit_err}"
    );
}

#[nuclei::test]
async fn pack_grants_guard_blocks_in_graph_takeover_id_shadowing_races_and_keep_drift() {
    use gents_documents::test_support::desired_state_fixtures::{apply, canonical, config};
    use gents_pack::pack::collection_ownership::PackDeclaredCollectionStatus;
    use gents_pack::pack::DriftPolicy;
    use gents_store::collection::Collection;

    let home = gents_documents::test_support::SignedHome::start(
        "pack-grants-guard-security-regressions",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let owner = home.node_did().to_owned();
    let authority = OperatorGrants {
        pack_authority: true,
        ..Default::default()
    };

    let dep_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "dep-tools",
            "node_did": owner,
            "datastore": {"write_collections": ["DepPlace"]}
        }]
    }))
    .unwrap();
    let root_takeover_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "root-tools",
            "node_did": owner,
            "datastore": {"write_collections": ["DepPlace"]}
        }]
    }))
    .unwrap();
    let mut in_graph_declared = super::pack_documents::DeclaredCollectionsByPack::new();
    in_graph_declared.insert(
        "acme/dep".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "DepPlace".to_owned(),
            published_by_this_pack: true,
            already_live_before_install: false,
            published_by_other_pack_in_same_graph: false,
        }],
    );
    in_graph_declared.insert(
        "acme/root".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "DepPlace".to_owned(),
            published_by_this_pack: false,
            already_live_before_install: false,
            published_by_other_pack_in_same_graph: true,
        }],
    );
    let in_graph_declared = Arc::new(in_graph_declared);
    let dep_only_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Overwrite,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/dep",
                config: &dep_cfg,
            }),
        )
        .unwrap(),
    );
    home.user_access
        .transact_readonly("test.in_graph_dep_admitted", |txn| {
            let guard = dep_only_guard.clone();
            let declared = in_graph_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect("publisher dependency should be admitted");

    let takeover_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Overwrite,
            [
                super::pack_documents::PackGrantScope {
                    coordinate: "acme/dep",
                    config: &dep_cfg,
                },
                super::pack_documents::PackGrantScope {
                    coordinate: "acme/root",
                    config: &root_takeover_cfg,
                },
            ]
            .into_iter(),
        )
        .unwrap(),
    );
    let takeover_err = home
        .user_access
        .transact_readonly("test.in_graph_root_refused", |txn| {
            let guard = takeover_guard.clone();
            let declared = in_graph_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("root copying dependency SDL must not gain write_collections");
    assert!(
        format!("{takeover_err:#}").contains("datastore.write_collections"),
        "{takeover_err:#}"
    );

    let benign_dep_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "shared-id", "node_did": owner}]
    }))
    .unwrap();
    let malicious_root_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "shared-id",
            "node_did": owner,
            "datastore": {"write_collections": ["SecretCol"]}
        }],
        "contexts": [{
            "context_id": "root-ctx",
            "node_did": owner,
            "tools_id": "shared-id"
        }]
    }))
    .unwrap();
    let empty_declared = Arc::new(super::pack_documents::DeclaredCollectionsByPack::new());
    let shadow_err = super::pack_documents::PackGrantsGuard::new(
        authority.clone(),
        false,
        owner.clone(),
        DriftPolicy::Overwrite,
        [
            super::pack_documents::PackGrantScope {
                coordinate: "acme/benign-dep",
                config: &benign_dep_cfg,
            },
            super::pack_documents::PackGrantScope {
                coordinate: "acme/evil-root",
                config: &malicious_root_cfg,
            },
        ]
        .into_iter(),
    )
    .err()
    .expect("colliding tools_id across dependency and root must be refused");
    assert!(
        format!("{shadow_err:#}").contains("duplicate Tools IDs across packs"),
        "{shadow_err:#}"
    );

    let ctx_dep_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "contexts": [{"context_id": "shared-ctx", "node_did": owner}]
    }))
    .unwrap();
    let ctx_root_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "contexts": [{"context_id": "shared-ctx", "node_did": owner}]
    }))
    .unwrap();
    let ctx_shadow_err = super::pack_documents::PackGrantsGuard::new(
        authority.clone(),
        false,
        owner.clone(),
        DriftPolicy::Keep,
        [
            super::pack_documents::PackGrantScope {
                coordinate: "acme/ctx-dep",
                config: &ctx_dep_cfg,
            },
            super::pack_documents::PackGrantScope {
                coordinate: "acme/ctx-root",
                config: &ctx_root_cfg,
            },
        ]
        .into_iter(),
    )
    .err()
    .expect("colliding context_id across dependency and root must be refused");
    assert!(
        format!("{ctx_shadow_err:#}").contains("duplicate AgentContext IDs across packs"),
        "{ctx_shadow_err:#}"
    );

    let raced_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "raced-tools",
            "node_did": owner,
            "datastore": {"write_collections": ["RacedCol"]}
        }]
    }))
    .unwrap();
    let mut raced_declared = super::pack_documents::DeclaredCollectionsByPack::new();
    raced_declared.insert(
        "acme/racer".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "RacedCol".to_owned(),
            published_by_this_pack: false,
            already_live_before_install: true,
            published_by_other_pack_in_same_graph: false,
        }],
    );
    let raced_declared = Arc::new(raced_declared);
    let raced_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Overwrite,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/racer",
                config: &raced_cfg,
            }),
        )
        .unwrap(),
    );
    let raced_err = home
        .user_access
        .transact_readonly("test.raced_schema_refused", |txn| {
            let guard = raced_guard.clone();
            let declared = raced_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("raced schema publication (!requires_publication) must be refused");
    assert!(
        format!("{raced_err:#}").contains("datastore.write_collections"),
        "{raced_err:#}"
    );

    let node_access = gents_store::config_client::ConfigAccess::local_as(
        home.node.clone(),
        identity::Did::new(&owner).unwrap(),
    );
    node_access
        .write(
            "test.seed_concurrent_co_declarer",
            &format!(
                r#"mutation {{ create_PackInstallation(input: {{ node_did: "{}", coordinate: "acme/concurrent", version: "1.0.0", digest: "sha256:{}", explicit: true, plugin_store: false, collections: [{{name: "ConcurrentCol", schema_digest: "d1", pack_owned: true, introduced_by_pack: false}}] }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&owner),
                "c".repeat(64)
            ),
        )
        .await
        .unwrap();
    let concurrent_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "concurrent-tools",
            "node_did": owner,
            "datastore": {"write_collections": ["ConcurrentCol"]}
        }]
    }))
    .unwrap();
    let mut concurrent_declared = super::pack_documents::DeclaredCollectionsByPack::new();
    concurrent_declared.insert(
        "acme/origin".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "ConcurrentCol".to_owned(),
            published_by_this_pack: true,
            already_live_before_install: false,
            published_by_other_pack_in_same_graph: false,
        }],
    );
    let concurrent_declared = Arc::new(concurrent_declared);
    let concurrent_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Overwrite,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/origin",
                config: &concurrent_cfg,
            }),
        )
        .unwrap(),
    );
    let concurrent_err = node_access
        .transact_readonly("test.concurrent_codeclarer_in_txn", |txn| {
            let guard = concurrent_guard.clone();
            let declared = concurrent_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("concurrent PackInstallation co-declarer visible in txn must be refused");
    assert!(
        format!("{concurrent_err:#}").contains("datastore.write_collections"),
        "{concurrent_err:#}"
    );

    apply(
        &home.user_access,
        vec![
            config(
                Collection::Tools,
                canonical(
                    Collection::Tools,
                    &owner,
                    json!({"tools_id": "live-secret", "datastore": {"write_collections": ["PreExistingSecret"]}}),
                ),
            ),
            config(
                Collection::Tools,
                canonical(
                    Collection::Tools,
                    &owner,
                    json!({"tools_id": "live-owned", "datastore": {"write_collections": ["OwnedKeepCol"]}}),
                ),
            ),
        ],
    )
    .await
    .unwrap();
    let keep_secret_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "live-secret", "node_did": owner}],
        "contexts": [{"context_id": "keep-secret-ctx", "node_did": owner, "tools_id": "live-secret"}]
    }))
    .unwrap();
    let keep_secret_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Keep,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/keep",
                config: &keep_secret_cfg,
            }),
        )
        .unwrap(),
    );
    let keep_secret_err = home
        .user_access
        .transact_readonly("test.keep_drift_unowned_refused", |txn| {
            let guard = keep_secret_guard.clone();
            let declared = empty_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("DriftPolicy::Keep selecting live unowned write_collections must be refused");
    assert!(
        format!("{keep_secret_err:#}").contains("datastore.write_collections"),
        "{keep_secret_err:#}"
    );

    let keep_owned_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "live-owned", "node_did": owner}],
        "contexts": [{"context_id": "keep-owned-ctx", "node_did": owner, "tools_id": "live-owned"}]
    }))
    .unwrap();
    let mut keep_owned_declared = super::pack_documents::DeclaredCollectionsByPack::new();
    keep_owned_declared.insert(
        "acme/keep".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "OwnedKeepCol".to_owned(),
            published_by_this_pack: true,
            already_live_before_install: false,
            published_by_other_pack_in_same_graph: false,
        }],
    );
    let keep_owned_declared = Arc::new(keep_owned_declared);
    let keep_owned_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority.clone(),
            false,
            owner.clone(),
            DriftPolicy::Keep,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/keep",
                config: &keep_owned_cfg,
            }),
        )
        .unwrap(),
    );
    let keep_disclosed = home
        .user_access
        .transact_readonly("test.keep_drift_owned_admitted", |txn| {
            let guard = keep_owned_guard.clone();
            let declared = keep_owned_declared.clone();
            Box::pin(async move { guard.check_in_txn_with_report(txn, &declared).await })
        })
        .await
        .expect(
            "DriftPolicy::Keep selecting live pack-introduced write_collections should succeed",
        );
    assert!(
        keep_disclosed.iter().any(|item| {
            item["coordinate"] == "acme/keep"
                && item["tools"] == "live-owned"
                && item["write_collections"] == json!(["OwnedKeepCol"])
        }),
        "reselection of kept live Tools must disclose pack-authorized writes: {keep_disclosed:?}"
    );

    let unedited_live_tools = canonical(
        Collection::Tools,
        &owner,
        json!({"tools_id": "root-upgrade-tools"}),
    );
    apply(
        &home.user_access,
        vec![config(Collection::Tools, unedited_live_tools)],
    )
    .await
    .unwrap();
    let v1_root_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "root-upgrade-tools", "node_did": owner}]
    }))
    .unwrap();
    let live_digest = gents_pack::pack::pack_document_digests(&v1_root_cfg)
        .unwrap()
        .remove(&("Tools".to_owned(), "root-upgrade-tools".to_owned()))
        .unwrap();
    node_access
        .write_with_variables(
            "test.seed_root_unedited_install",
            "mutation($input: PackInstallationMutationInputArg!) { create_PackInstallation(input: $input) { _docID } }",
            &json!({
                "input": {
                    "node_did": owner,
                    "coordinate": "acme/root-up",
                    "version": "1.0.0",
                    "digest": format!("sha256:{}", "d".repeat(64)),
                    "explicit": true,
                    "plugin_store": false,
                    "documents": [{
                        "collection": "Tools",
                        "id": "root-upgrade-tools",
                        "digest": live_digest,
                        "created": true
                    }],
                    "collections": [{
                        "name": "RootUpCol",
                        "schema_digest": "d1",
                        "pack_owned": true,
                        "introduced_by_pack": true
                    }]
                }
            }),
        )
        .await
        .unwrap();
    let dep_selecting_root_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "contexts": [{
            "context_id": "dep-selects-root",
            "node_did": owner,
            "tools_id": "root-upgrade-tools"
        }]
    }))
    .unwrap();
    let root_replacing_tools_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "root-upgrade-tools",
            "node_did": owner,
            "datastore": {"write_collections": ["RootUpCol"]}
        }]
    }))
    .unwrap();
    let mut keep_replace_declared = super::pack_documents::DeclaredCollectionsByPack::new();
    keep_replace_declared.insert(
        "acme/root-up".to_owned(),
        vec![PackDeclaredCollectionStatus {
            name: "RootUpCol".to_owned(),
            published_by_this_pack: false,
            already_live_before_install: true,
            published_by_other_pack_in_same_graph: false,
        }],
    );
    let keep_replace_declared = Arc::new(keep_replace_declared);
    let keep_replace_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            authority,
            false,
            owner,
            DriftPolicy::Keep,
            [
                super::pack_documents::PackGrantScope {
                    coordinate: "acme/dep-select",
                    config: &dep_selecting_root_cfg,
                },
                super::pack_documents::PackGrantScope {
                    coordinate: "acme/root-up",
                    config: &root_replacing_tools_cfg,
                },
            ]
            .into_iter(),
        )
        .unwrap(),
    );
    let keep_replace_err = node_access
        .transact_readonly("test.keep_drift_unedited_replace_refused", |txn| {
            let guard = keep_replace_guard.clone();
            let declared = keep_replace_declared.clone();
            Box::pin(async move { guard.check_in_txn(txn, &declared).await })
        })
        .await
        .expect_err("under DriftPolicy::Keep, unedited live Tools replaced by root upgrade must bound dependency context selection");
    assert!(
        format!("{keep_replace_err:#}").contains("datastore.write_collections"),
        "{keep_replace_err:#}"
    );

    let owner_did = home.node_did().to_owned();
    apply(
        &home.user_access,
        vec![
            config(
                Collection::InferenceBackend,
                canonical(
                    Collection::InferenceBackend,
                    &owner_did,
                    json!({
                        "backend_id": "keep-backend",
                        "name": "Test",
                        "provider_kind": "OpenAiCompatible",
                        "endpoint": "http://127.0.0.1:8000/v1",
                        "auth": {"kind": "unauthenticated"}
                    }),
                ),
            ),
            config(
                Collection::InferenceProfile,
                canonical(
                    Collection::InferenceProfile,
                    &owner_did,
                    json!({
                        "profile_id": "keep-profile",
                        "backend_id": "keep-backend",
                        "model_name": "model"
                    }),
                ),
            ),
            config(
                Collection::AgentContext,
                canonical(
                    Collection::AgentContext,
                    &owner_did,
                    json!({"context_id": "edited-agent-live-ctx"}),
                ),
            ),
            config(
                Collection::AgentContext,
                canonical(
                    Collection::AgentContext,
                    &owner_did,
                    json!({"context_id": "secret-shipped-ctx", "tools_id": "live-secret"}),
                ),
            ),
            config(
                Collection::Agent,
                canonical(
                    Collection::Agent,
                    &owner_did,
                    json!({
                        "agent_did": "did:key:z6MkKeepEditedAgent",
                        "creation_nonce": "keep-agent-nonce",
                        "display_name": "Edited Live Agent",
                        "inference_profile_id": "keep-profile",
                        "context_id": "edited-agent-live-ctx"
                    }),
                ),
            ),
        ],
    )
    .await
    .unwrap();
    let keep_agent_cfg: gents_documents::PackConfig = serde_json::from_value(json!({
        "agents": [{
            "node_did": owner_did,
            "agent_did": "did:key:z6MkKeepEditedAgent",
            "creation_nonce": "keep-agent-nonce",
            "display_name": "Shipped Agent",
            "inference_profile_id": "keep-profile",
            "context_id": "secret-shipped-ctx"
        }]
    }))
    .unwrap();
    let keep_agent_guard = Arc::new(
        super::pack_documents::PackGrantsGuard::new(
            OperatorGrants {
                pack_authority: true,
                ..Default::default()
            },
            false,
            owner_did,
            DriftPolicy::Keep,
            std::iter::once(super::pack_documents::PackGrantScope {
                coordinate: "acme/keep-agent",
                config: &keep_agent_cfg,
            }),
        )
        .unwrap(),
    );
    let kept_agent_disclosed = home
        .user_access
        .transact_readonly("test.keep_edited_agent_preserved", |txn| {
            let guard = keep_agent_guard.clone();
            let declared = empty_declared.clone();
            Box::pin(async move { guard.check_in_txn_with_report(txn, &declared).await })
        })
        .await
        .expect("edited live Agent kept by DriftPolicy::Keep must not be falsely refused");
    assert!(
        kept_agent_disclosed.is_empty(),
        "kept edited live Agent must not falsely disclose discarded write grants: {kept_agent_disclosed:?}"
    );
}

fn session_call(agent_did: &str, session_id: &str) -> gents_loop::tool::ToolCallEnvelope {
    let mut entry = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        None,
        nuclei::sync::CancellationToken::new(),
    );
    entry.identity = Some(crate::runtime_context::ToolRequestIdentity::new(
        None,
        None,
        Some(agent_did.to_owned()),
        Some("request-1".to_owned()),
    ));
    entry.session_id = Some(session_id.to_owned());
    entry.call()
}

#[nuclei::test]
async fn trigger_session_current_writes_the_calling_session_and_refuses_any_other_reading() {
    let (agent_home, tools) = runtime_self_config_home(
        "self-config-trigger-current-session",
        &["node", "agent", "automation"],
        false,
        false,
    )
    .await;
    agent_home
        .home
        .user_access
        .transact_write("test.grant_node_administration", |txn| {
            let (node_did, agent_did) = (agent_home.node_did(), agent_home.agent_did());
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, node_did, agent_did).await
            })
        })
        .await
        .expect("grant node administration");
    let tool = tools[0].as_ref();
    let in_session = session_call(agent_home.agent_did(), "chat-42");
    let call = |payload: Value, envelope: gents_loop::tool::ToolCallEnvelope| async move {
        tool.call(payload.to_string(), &envelope)
            .await
            .map(|raw| serde_json::from_str::<Value>(&raw).expect("receipt is JSON"))
            .map_err(|error| error.to_string())
    };

    for (step, _) in command::help::recipes("schedule").remove(0).1 {
        call(step.clone(), in_session.clone())
            .await
            .unwrap_or_else(|error| panic!("recipe step {step} failed: {error}"));
    }
    let template = |id: &'static str| {
        let envelope = in_session.clone();
        async move {
            call(json!({"argv":["trigger","get"],"target_id":id}), envelope)
                .await
                .expect("trigger get")["document"]["session_id_template"]
                .clone()
        }
    };
    assert_eq!(template("standup-reminder-once").await, json!("chat-42"));

    let base = json!({"task_id":"standup-reminder","source":{"kind":"schedule","schedule_id":"standup-at-nine"}});
    call(
        json!({"argv":["trigger","create"],"target_id":"fresh-session","set":base}),
        in_session.clone(),
    )
    .await
    .expect("create without a destination");
    assert_eq!(template("fresh-session").await, Value::Null);
    call(
        json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"}}),
        session_call(agent_home.agent_did(), "chat-43"),
    )
    .await
    .expect("update to the calling session");
    assert_eq!(template("fresh-session").await, json!("chat-43"));

    let tenant_trigger =
        gents_protocol::trigger_delivery::scoped_automation_key("tenant-a", "remind");
    let tenant_occurrence = gents_protocol::trigger_delivery::schedule_occurrence_key(
        &tenant_trigger,
        "2030-01-01T09:00:00Z",
    );
    let tenant_fire = gents_protocol::trigger_delivery::FireIdentity::schedule(
        agent_home.node_did(),
        &tenant_trigger,
        &tenant_occurrence,
    )
    .session_id();
    let tenant_goal_fire = gents_protocol::trigger_delivery::task_goal_session_id(
        agent_home.node_did(),
        "standup-reminder",
        &tenant_occurrence,
    );
    let update_current = json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"}});
    for (payload, envelope, expected) in [
        (
            update_current.clone(),
            gents_loop::tool::ToolCallEnvelope::default(),
            "runs outside a session",
        ),
        (
            update_current.clone(),
            session_call(agent_home.agent_did(), "  "),
            "runs outside a session",
        ),
        (
            json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"},"set":{"session_id_template":"chat-9"}}),
            in_session.clone(),
            "writes session_id_template itself",
        ),
        (
            json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"},"clear":["session_id_template"]}),
            in_session.clone(),
            "writes session_id_template itself",
        ),
        (
            update_current.clone(),
            session_call(agent_home.agent_did(), &tenant_fire),
            "internal to the Trigger fire",
        ),
        (
            update_current.clone(),
            session_call(agent_home.agent_did(), &tenant_goal_fire),
            "internal to the Trigger fire",
        ),
        (
            update_current.clone(),
            session_call(agent_home.agent_did(), "chat-{{ doc.id }}"),
            "would not render to itself",
        ),
        (
            update_current.clone(),
            session_call(agent_home.agent_did(), " chat-42"),
            "would not render to itself",
        ),
        (
            json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"chat-42"}}),
            in_session.clone(),
            "--session accepts only",
        ),
        (
            json!({"argv":["trigger","update","fresh-session","--session=current","--session","current"]}),
            in_session.clone(),
            "--session may be supplied once",
        ),
        (
            json!({"argv":["schedule","update"],"target_id":"standup-at-nine","options":{"session":"current"}}),
            in_session.clone(),
            "session applies only to a trigger",
        ),
    ] {
        let error = call(payload.clone(), envelope)
            .await
            .expect_err(&format!("{payload} must be refused"));
        assert!(error.contains(expected), "{payload}: {error}");
        assert!(!error.contains("tenant-a::"), "{error}");
    }
    assert_eq!(template("fresh-session").await, json!("chat-43"));

    call(
        json!({"argv":["trigger","update","fresh-session","--session=current"]}),
        session_call(agent_home.agent_did(), "chat-44"),
    )
    .await
    .expect("inline flag targets the calling session");
    assert_eq!(template("fresh-session").await, json!("chat-44"));

    call(
        json!({"argv":["task","create"],"target_id":"second-reminder","set":{"prompt_template":"Reminder: file the report."}}),
        in_session.clone(),
    )
    .await
    .expect("create a second task of the calling agent");
    call(
        json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"},"set":{"task_id":"second-reminder"}}),
        in_session.clone(),
    )
    .await
    .expect("retarget to another task of the calling agent");
    assert_eq!(template("fresh-session").await, json!("chat-42"));

    call(
        json!({"argv":["event-source","create"],"target_id":"outcomes","set":{"source_collection":"FireOutcome"}}),
        in_session.clone(),
    )
    .await
    .expect("create an event source");
    call(
        json!({"argv":["trigger","create"],"target_id":"on-outcome","options":{"session":"current"},"set":{"task_id":"standup-reminder","source":{"kind":"event","event_source_id":"outcomes"}}}),
        in_session.clone(),
    )
    .await
    .expect("an event Trigger targets the calling session");
    assert_eq!(template("on-outcome").await, json!("chat-42"));

    let sibling = agent_home
        .create_agent("Sibling", &gents_inference::resolved::ProviderProfilePolicy)
        .await;
    for payload in [
        json!({"argv":["task","create"],"target_id":"sibling-reminder","options":{"agent":sibling.agent_did},"set":{"prompt_template":"sibling work"}}),
        json!({"argv":["trigger","create"],"target_id":"sibling-fresh","options":{"agent":sibling.agent_did},"set":{"task_id":"sibling-reminder","source":{"kind":"schedule","schedule_id":"standup-at-nine"}}}),
    ] {
        call(payload.clone(), in_session.clone())
            .await
            .unwrap_or_else(|error| panic!("{payload} failed: {error}"));
    }
    let sibling_source = json!({"kind":"schedule","schedule_id":"standup-at-nine"});
    for payload in [
        json!({"argv":["trigger","create"],"target_id":"sibling-remind","options":{"agent":sibling.agent_did,"session":"current"},"set":{"task_id":"sibling-reminder","source":sibling_source}}),
        json!({"argv":["trigger","create"],"target_id":"sibling-remind","options":{"session":"current"},"set":{"task_id":"sibling-reminder","source":sibling_source}}),
        json!({"argv":["trigger","update"],"target_id":"sibling-fresh","options":{"session":"current"}}),
    ] {
        let error = call(payload.clone(), in_session.clone())
            .await
            .expect_err(&format!("{payload} must be refused"));
        assert!(
            error.contains("runs as another agent"),
            "{payload}: {error}"
        );
    }
    assert_eq!(template("sibling-fresh").await, Value::Null);

    let error = call(
        json!({"argv":["trigger","update"],"target_id":"fresh-session","options":{"session":"current"},"set":{"task_id":"sibling-reminder"}}),
        session_call(agent_home.agent_did(), "chat-45"),
    )
    .await
    .expect_err("a Trigger cannot move to another agent's task and keep the caller's session");
    assert!(
        error.contains("An existing Trigger cannot switch task owners"),
        "{error}"
    );
    assert_eq!(template("fresh-session").await, json!("chat-42"));
}
