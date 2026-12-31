use super::*;
use std::sync::Arc;
use std::time::Duration;

use gents_inference::resolved::SamplingConfig;
use gents_loop::completion_retry::CompletionRetryProfileFields;
use gents_protocol::row::AgentRequest;
use gents_store::identity::{KeyIdentity, NodeIdentity, RuntimeNode};

fn request() -> AgentRequest {
    AgentRequest {
        retry_parent_request_doc_id: None,
        purpose: gents_protocol::request_admission::RequestPurpose::Normal,
        doc_id: String::new(),
        request_id: "request-123".to_string(),
        node_did: String::new(),
        requester_did: None,
        agent_did: "agent-test".to_owned(),
        session_id: "session-456".to_string(),
        content: String::new(),
        max_total_tokens: None,
        max_turns: None,
        input: Default::default(),
        execution_origin: Some("interactive".to_string()),
        created_at: String::new(),
        deadline: None,
        execution_generation: None,
        execution_lease_expires_at: None,
        execution_lease_secs: None,
        request_hop: 0,
        interrupt_generation: None,
        caused_by_parent_request_id: None,
        caused_by_parent_request_doc_id: None,
        caused_by_parent_tool_call_id: None,
        caused_by_parent_tool_call_doc_id: None,
        caused_by_trigger_id: None,
        caused_by_trigger_kind: None,
        caused_by_source_doc_id: None,
        caused_by_correlation: None,
        caused_by_trigger_context: None,
        workspace_id: None,
        workspace_owner_node_did: None,
        workspace_authority: None,
        workspace_seal_hash: None,
        executed_model_name: None,
        executed_reasoning_effort: None,
        executed_service_tier: None,
        executed_inference_profile_id: None,
        executed_runtime_generation: None,
    }
}

#[test]
fn openrouter_additional_params_require_parameters() {
    let value = provider_additional_params(
        BackendProviderKind::OpenRouter,
        gents_loop::openai_wire::OpenAiWireApi::Responses,
        gents_inference::backends::setup::OPENAI_ENDPOINT,
    )
    .expect("OpenRouter should contribute additional params");

    assert_eq!(
        value,
        serde_json::json!({ "provider": { "require_parameters": true } })
    );
}

#[test]
fn generated_responses_storage_cases_drive_loop_config() {
    gents_lean_vocab::families::prompt_assembly_responses_storage_family_vocabulary::replay(&[
        BackendProviderKind::OpenAiCompatible,
        BackendProviderKind::XaiGrokOAuth,
        BackendProviderKind::ChatGptCodex,
        BackendProviderKind::OpenRouter,
    ]);
    gents_lean_vocab::families::contracts_prompt_assembly_responses_storage::replay::<
        BackendProviderKind,
        gents_loop::openai_wire::OpenAiWireApi,
    >(|case| {
        let mut agent = agent_with_retry(Default::default());
        agent.backend_provider_kind = case.family;
        agent.openai_wire_api = case.wire;
        agent.backend_endpoint = case.endpoint.clone();
        let config = loop_config(
            &agent,
            "preamble".to_string(),
            0,
            CaptureScopeKind::Inference,
        );
        let request = gents_loop::provider::completion::CompletionRequest {
            chat_history: vec![
                gents_protocol::message::Message::system("preamble"),
                gents_protocol::message::Message::user("hi"),
            ],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            tool_choice: None,
            additional_params: config.additional_params.clone(),
            output_schema: None,
        };
        let body = config
            .provider_input_counter
            .project_body(&request)
            .expect("project body");
        let store = body.get("store").and_then(serde_json::Value::as_bool);
        let encrypted_include = body
            .get("include")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|include| {
                include.iter().any(|item| {
                    item.as_str() == Some(gents_loop::provider_patches::ENCRYPTED_REASONING_INCLUDE)
                })
            });
        gents_lean_vocab::families::contracts_prompt_assembly_responses_storage::ResponsesStorageOutput {
            store,
            encrypted_include,
        }
    });
}

#[test]
fn openai_responses_with_reasoning_sets_store_false_encrypted_include_and_bounded_cache_key() {
    use gents_documents::inference_defaults::ReasoningEffort;

    let mut agent = agent_with_retry(Default::default());
    agent.backend_provider_kind = BackendProviderKind::OpenAiCompatible;
    agent.openai_wire_api = gents_loop::openai_wire::OpenAiWireApi::Responses;
    agent.backend_endpoint = gents_inference::backends::setup::OPENAI_ENDPOINT.to_string();
    agent.model_name = "gpt-6.3-astra".to_string();
    agent.sampling.reasoning_effort = Some(ReasoningEffort::High);

    let mut req = request();
    req.session_id = format!(
        "trigger-session:56:did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH:schedule:{}",
        "x".repeat(110)
    );
    let config = loop_config_for_request(&agent, "preamble".to_string(), &req, None, 0, 0)
        .expect("loop config");
    let completion = gents_loop::provider::completion::CompletionRequest {
        chat_history: vec![
            gents_protocol::message::Message::system("preamble"),
            gents_protocol::message::Message::user("hi"),
        ],
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        tool_choice: None,
        additional_params: config.additional_params.clone(),
        output_schema: None,
    };
    let body = config
        .provider_input_counter
        .project_body(&completion)
        .expect("project body");
    assert_eq!(body["store"], false, "{body}");
    assert_eq!(body["reasoning"]["effort"], "high", "{body}");
    assert!(
        body["include"]
            .as_array()
            .is_some_and(|items| items.contains(&serde_json::json!(
                gents_loop::provider_patches::ENCRYPTED_REASONING_INCLUDE
            ))),
        "{body}"
    );
    let cache_key = body["prompt_cache_key"].as_str().expect("prompt_cache_key");
    assert_eq!(cache_key.len(), 64, "{body}");
}

#[test]
fn generated_responses_effort_cases_drive_loop_config() {
    use gents_documents::inference_defaults::ReasoningEffort;

    let parse = |value: &String| ReasoningEffort::parse(value).expect("Lean effort");
    gents_lean_vocab::families::contracts_prompt_assembly_responses_effort::replay(|case| {
        let mut agent = agent_with_retry(Default::default());
        agent.backend_provider_kind = BackendProviderKind::OpenAiCompatible;
        agent.openai_wire_api = gents_loop::openai_wire::OpenAiWireApi::Responses;
        agent.backend_endpoint = case.endpoint.clone();
        agent.sampling.reasoning_effort = case.requested.as_ref().map(parse);
        agent.resolved_reasoning_efforts = case
            .advertised
            .as_ref()
            .map(|values| values.iter().map(parse).collect());
        let config = loop_config(
            &agent,
            "preamble".to_string(),
            0,
            CaptureScopeKind::Inference,
        );
        let request = gents_loop::provider::completion::CompletionRequest {
            chat_history: vec![
                gents_protocol::message::Message::system("preamble"),
                gents_protocol::message::Message::user("hi"),
            ],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            tool_choice: None,
            additional_params: config.additional_params.clone(),
            output_schema: None,
        };
        let body = config
            .provider_input_counter
            .project_body(&request)
            .expect("project body");
        body.pointer("/reasoning/effort")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    });
}

#[test]
fn loop_config_for_request_rejects_unknown_retry_origin() {
    let agent = agent_with_retry(CompletionRetryProfileFields::default());
    let mut request = request();
    request.execution_origin = Some("legacy-or-missing".to_string());

    let Err(error) = loop_config_for_request(&agent, "preamble".to_string(), &request, None, 0, 0)
    else {
        panic!("unknown execution origin must fail closed");
    };
    assert!(error.to_string().contains("unknown execution_origin"));
}

/// A request that narrows the budget is what the failure reason must name, so a
/// short run is not blamed on the agent's ceiling.
#[test]
fn a_narrowing_request_reports_its_own_budget_and_provenance() {
    let agent = agent_with_retry(CompletionRetryProfileFields::default());
    let mut request = request();
    request.input.max_turns = Some(5);

    let budget = request_turn_budget(&agent, &request).unwrap();
    assert_eq!(budget.turns, 5);
    assert_eq!(
        budget.provenance,
        gents_inference::resolved::MaxTurnsProvenance::Request
    );
    let config =
        loop_config_for_request(&agent, "preamble".to_string(), &request, None, 0, 0).unwrap();
    assert_eq!(config.max_turns, 5, "the loop enforces the narrowed budget");
}

/// A redrive enforces the budget the first claim pinned: a request whose live
/// `max_turns` asks for more than the pin still runs under the pin.
#[test]
fn a_redrive_enforces_the_pin_its_first_claim_wrote() {
    let agent = agent_with_retry(CompletionRetryProfileFields::default());
    let mut request = request();
    request.input.max_turns = Some(5);
    request.max_turns = Some(2);

    let budget = request_turn_budget(&agent, &request).unwrap();
    assert_eq!(budget.turns, 2);
    let config =
        loop_config_for_request(&agent, "preamble".to_string(), &request, None, 0, 0).unwrap();
    assert_eq!(
        config.max_turns, 2,
        "the loop enforces the pin, not the request"
    );
}

/// Compatible in-flight profile adoption keeps a narrowed or claim-pinned turn
/// budget instead of widening it to the replacement agent ceiling.
#[test]
fn adopted_turn_settings_for_request_preserve_narrowed_and_pinned_turn_budgets() {
    let mut replacement = agent_with_retry(CompletionRetryProfileFields::default());
    replacement.max_turns = 40;
    replacement.max_turns_provenance =
        gents_inference::resolved::MaxTurnsProvenance::ExecutionProfile;

    let mut narrowed = request();
    narrowed.input.max_turns = Some(5);
    let (adopted, provenance) =
        adopted_turn_settings_for_request(&replacement, &narrowed, None).unwrap();
    assert_eq!(adopted.max_turns, 5);
    assert_eq!(
        provenance,
        gents_inference::resolved::MaxTurnsProvenance::Request
    );

    let mut pinned = request();
    pinned.max_turns = Some(3);
    let (adopted, provenance) =
        adopted_turn_settings_for_request(&replacement, &pinned, None).unwrap();
    assert_eq!(adopted.max_turns, 3);
    assert_eq!(
        provenance,
        gents_inference::resolved::MaxTurnsProvenance::ExecutionProfile
    );
}

fn agent_with_retry(completion_retry: CompletionRetryProfileFields) -> ResolvedAgent {
    let identity = Arc::new(
        KeyIdentity::load_or_create(
            std::env::temp_dir().join(format!("completion-factory-{}.key", uuid::Uuid::new_v4())),
            None,
        )
        .unwrap(),
    );
    let binding = gents_store::identity::provision_agent_identity(identity.as_ref()).unwrap();
    agent_with_binding(identity, &binding, completion_retry)
}

fn agent_with_binding(
    identity: Arc<dyn NodeIdentity>,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    completion_retry: CompletionRetryProfileFields,
) -> ResolvedAgent {
    let node = Arc::new(RuntimeNode {
        node_did: identity.did().to_string(),
        identity,
        default_agent_did: binding.agent_did.clone(),
        display_name: None,
        enabled: true,
    });

    let agent_identity =
        gents_store::identity::resolve_agent_identity(node.identity.as_ref(), binding).unwrap();
    let agent_did = binding.agent_did.clone();
    ResolvedAgent {
        configuration: gents_inference::resolved::ResolvedConfiguration::Static,
        profile_id: None,
        agent_did,
        display_name: None,
        agent_identity,
        node,
        backend_id: Some("backend-general".to_string()),
        backend_provider_kind: BackendProviderKind::OpenAiCompatible,
        openai_wire_api: gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        backend_endpoint: "http://127.0.0.1:8999/v1".to_string(),
        claude_platform: None,
        client_version: None,
        backend_auth: gents_documents::BackendAuth::Unauthenticated,
        model_name: gents_inference::resolved::DEFAULT_MODEL_NAME.to_string(),
        service_tier: None,
        replay_plaintext_reasoning: false,
        resolved_reasoning_efforts: None,
        context_window: gents_inference::resolved::DEFAULT_CONTEXT_WINDOW,
        max_output_tokens: gents_inference::resolved::DEFAULT_MAX_OUTPUT_TOKENS,
        max_turns: gents_inference::resolved::DEFAULT_MAX_TURNS,
        max_turns_provenance: gents_inference::resolved::MaxTurnsProvenance::Default,
        system_prompt: "system".to_string(),
        message_time_mode: Default::default(),
        compaction: None,
        compaction_inference: None,
        max_total_tokens: None,
        max_invalid_tool_calls: gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
        repeated_tool_failure_limit: gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
        max_request_retries: gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
        request_workers: None,
        wait_cap: None,
        stream_batch_ms: gents_inference::resolved::DEFAULT_STREAM_BATCH_MS,
        stream_liveness_timeout: Duration::from_secs(
            gents_documents::inference_defaults::DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
        ),
        deadline_duration: Duration::from_secs(
            gents_documents::inference_defaults::DEFAULT_DEADLINE_DURATION_SECS,
        ),
        title_timeout: Duration::from_secs(gents_inference::resolved::DEFAULT_TITLE_TIMEOUT_SECS),
        provider_idle_timeout: Duration::from_secs(
            gents_inference::resolved::DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS,
        ),
        completion_retry,
        sampling: SamplingConfig::default(),
        skills: Vec::new(),
        oauth_pool: Vec::new(),
    }
}

#[test]
fn prior_usage_decode_fails_closed_on_malformed_payload() {
    let err = super::prior_usage_rows_from_response(Some(&serde_json::json!({"not": "an-array"})))
        .expect_err("object payload must not decode as empty usage");
    assert!(
        err.to_string().contains("not a row array"),
        "unexpected error: {err}"
    );
    assert!(super::prior_usage_rows_from_response(None)
        .unwrap()
        .is_empty());
    assert!(
        super::prior_usage_rows_from_response(Some(&serde_json::Value::Null))
            .unwrap()
            .is_empty()
    );
    let rows = super::prior_usage_rows_from_response(Some(&serde_json::json!([
        {"prompt_tokens": 100, "completion_tokens": 50},
        {"prompt_tokens": 200, "completion_tokens": 10},
    ])))
    .unwrap();
    assert_eq!(
        gents_loop::provider_usage::sum_charged_from_persisted_parts(
            rows.into_iter()
                .map(|row| (row.prompt_tokens, row.completion_tokens))
        )
        .unwrap(),
        360
    );
}

#[test]
fn prior_usage_decode_rejects_partial_or_negative_components() {
    for payload in [
        serde_json::json!([{"prompt_tokens": 100, "completion_tokens": null}]),
        serde_json::json!([{"prompt_tokens": null, "completion_tokens": 50}]),
        serde_json::json!([{"prompt_tokens": -1, "completion_tokens": 50}]),
        serde_json::json!([{"prompt_tokens": 100, "completion_tokens": -1}]),
    ] {
        let rows = super::prior_usage_rows_from_response(Some(&payload)).unwrap();
        assert!(
            gents_loop::provider_usage::sum_charged_from_persisted_parts(
                rows.into_iter()
                    .map(|row| (row.prompt_tokens, row.completion_tokens))
            )
            .is_err(),
            "invalid durable usage must fail closed: {payload}"
        );
    }
}

#[nuclei::test]
async fn rehydrates_aggregate_budget_from_durable_inference_calls() {
    for case in gents_lean_vocab::families::budget_rehydration_ledger::cases::<String>() {
        let signed_home = gents_documents::test_support::SignedHome::enroll(
            crate::support::trial_store("completion-budget-rehydration").await,
            "completion-budget-rehydration",
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, owner) = signed_home.into_parts();
        let node = db.node.clone();
        let agent = agent_with_binding(
            db.node_identity.clone(),
            &binding,
            CompletionRetryProfileFields::default(),
        );
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            identity::Did::new(&agent.agent_did).unwrap(),
            agent.agent_identity.as_ref(),
        )
        .unwrap();
        let create = gents_session::request::lifecycle::build_signed_client_request(
            &owner,
            gents_session::request::lifecycle::RequestSpec::new(
                gents_protocol::request_admission::RequestPurpose::Normal,
                gents_session::request::lifecycle::RequestIdentity {
                    request_id: "req-budget".into(),
                    node_did: agent.node_did().into(),
                    requester_did: Some(user.did().into()),
                    agent_did: agent.agent_did.clone(),
                    session_id: "session-budget".into(),
                    content: "Resume the request".into(),
                    execution_origin:
                        gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                    created_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                },
                gents_protocol::request_admission::AgentRequestAdmissionRecord::client(user.did()),
            ),
            gents_session::request::lifecycle::RequestSigner::Identity(&user),
        )
        .await
        .unwrap();
        let session_doc_id = create.session_doc_id.clone().unwrap();
        gents_session::request::lifecycle::submit_client_request(&owner, &create)
            .await
            .unwrap();
        let response = access
            .execute(&format!(
                "{{ AgentRequest {{ {} }} }}",
                gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
            ))
            .await
            .unwrap();
        let row: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
        let parent = row.try_into().unwrap();
        let authority = gents_store::test_support::no_enrollment_authority();
        let verifier = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
            node.clone(),
            db.node_identity.clone(),
            authority,
        );
        let (parent, admission) = verifier
            .verify_fresh_for_claim(&parent, &agent.agent_did)
            .await
            .unwrap();
        let mut lifecycle =
            gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
                node.clone(),
                parent,
                120,
                gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                agent.backend_id.clone().unwrap(),
            );
        lifecycle
            .bind_managed_agent(agent.agent_identity.as_ref())
            .unwrap();
        lifecycle.set_client_claim_admission(admission);
        lifecycle
            .set_configured_max_total_tokens(case.input.pinned_limit.filter(|limit| *limit != 0));
        assert_eq!(
            lifecycle.claim_with_identity().await.unwrap(),
            gents_session::request::lifecycle::ClaimOutcome::Claimed
        );
        let mut request = lifecycle.request().clone();
        if case.input.pinned_limit == Some(0) {
            let doc_id = escape_graphql_string(&request.doc_id);
            access
                .write(
                    "test.observed_zero_budget",
                    &format!("mutation {{ update_AgentRequest(docID: \"{doc_id}\", input: {{ max_total_tokens: 0 }}) {{ _docID }} }}"),
                )
                .await
                .unwrap();
            let response = access
                .execute(&format!(
                    "{{ AgentRequest(filter: {{ _docID: {{ _eq: \"{doc_id}\" }} }}) {{ {} }} }}",
                    gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
                ))
                .await
                .unwrap();
            let row: gents_protocol::row::AgentRequestRow =
                serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
            request = row.try_into().unwrap();
        }
        let did = escape_graphql_string(agent.node_did());
        for (index, row) in case.input.rows.iter().enumerate() {
            let doc_id =
                escape_graphql_string(if row.request_doc_id == case.input.request_doc_id {
                    &request.doc_id
                } else {
                    &row.request_doc_id
                });
            let call_id = escape_graphql_string(&format!("rehydrate-{index}"));
            let call_kind = escape_graphql_string(&row.kind);
            let prompt = row.prompt_tokens;
            let completion = row.completion_tokens;
            let seed = format!(
                r#"mutation {{
                create_InferenceCall(input: {{
                    _filed_underID: "{session_doc_id}"
                    call_id: "{call_id}"
                    runtime_instance_id: "runtime-rehydrate"
                    request_id: "req-budget"
                    request_doc_id: "{doc_id}"
                    call_seq: {index}
                    backend_id: "backend-rehydrate"
                    agent_did: "{agent_did}"
                    node_did: "{did}"
                    call_kind: "{call_kind}"
                    attempt: 1
                    call_state: "completed"
                    prompt_tokens: {prompt}
                    completion_tokens: {completion}
                    usage_completeness: "complete"
                    queue_depth_at_enqueue: 0
                    controller_generation: 1
                    backend_config_fingerprint: "fp"
                }}) {{ _docID }}
            }}"#,
                agent_did = escape_graphql_string(&agent.agent_did),
            );
            access
                .transact_write("test.budget_call", |txn| {
                    let seed = &seed;
                    let session_doc_id = &session_doc_id;
                    Box::pin(async move {
                        let response = txn.execute(seed).await?;
                        let doc_id =
                            gents_store::graphql::created_doc_id(&response, "InferenceCall")?;
                        txn.add_resource_relationship(
                            "InferenceCall",
                            &doc_id,
                            "parent",
                            "sessions",
                            session_doc_id,
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", case.input.name));
        }
        let budget = aggregate_token_budget_for_request(&access, &request)
            .await
            .unwrap_or_else(|error| panic!("{}: rehydrate: {error}", case.input.name));
        let observed = budget.map(|budget| {
            let ledger = budget.snapshot().expect("ledger");
            gents_lean_vocab::families::budget_rehydration_ledger::Ledger {
                limit: ledger.limit,
                used: ledger.used,
            }
        });
        node.shutdown().await.expect("node shutdown");
        case.check(observed);
    }
}

#[nuclei::test]
async fn every_loop_config_arms_the_capture_scope_it_was_built_for() {
    use gents_inference::rendered_request::scope::{
        claim_pending, test_scope, CaptureClaim, CaptureScopeKind,
    };
    use gents_inference::rendered_request::{
        AssemblyBuildPath, AssemblyTrace, RenderedRequestCaptureSink, RenderedRequestContext,
    };

    let agent = agent_with_retry(CompletionRetryProfileFields::default());
    let context = RenderedRequestContext {
        request_doc_id: "doc-1".to_string(),
        request_commit_cid: "bafy-request-commit".to_string(),
        request_id: "req-1".to_string(),
        node_did: "did:key:agent".to_string(),
        requester_did: String::new(),
        agent_did: "general".to_string(),
        session_id: "session-1".to_string(),
        model_name: "model".to_string(),
        provider_family: None,
    };
    let sink: RenderedRequestCaptureSink = Arc::new(|_| Box::pin(async { Ok(()) }));
    let scope = test_scope(context, sink);

    async {
        let call = gents_loop::provider_call::ProviderCall {
            capture: Some(scope),
            ..Default::default()
        };
        for (kind, expected) in [
            (CaptureScopeKind::Inference, "inference.1"),
            (CaptureScopeKind::Compaction, "compaction.1"),
            (
                CaptureScopeKind::CompactionFallback,
                "compaction_fallback.1",
            ),
            (CaptureScopeKind::Title, "title.1"),
            (CaptureScopeKind::OneShot, "oneshot.1"),
        ] {
            let config = loop_config(&agent, "preamble".to_string(), 0, kind);
            let on_rendered_request = config
                .on_rendered_request
                .clone()
                .expect("every production loop config installs an arming sink");
            on_rendered_request(
                &call,
                0,
                0,
                gents_loop::provider::completion::CompletionRequest {
                    chat_history: vec![gents_protocol::message::Message::user("hi")],
                    tools: Vec::new(),
                    temperature: None,
                    max_tokens: None,
                    tool_choice: None,
                    additional_params: None,
                    output_schema: None,
                },
                AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, Vec::new()),
            )
            .await
            .expect("arming never fails");

            let (_, claim) = claim_pending(call.capture.as_ref()).expect("a scope is installed");
            let CaptureClaim::Armed(pending) = claim else {
                panic!("{kind} did not arm a pending capture");
            };
            assert_eq!(
                pending.capture_scope, expected,
                "{kind} armed the wrong scope"
            );
        }
    }
    .await;
}

/// The one place the owner's wrap-up rule meets the loop: every scope the
/// family emits runs through the config the loop is built from.
#[test]
fn generated_completion_wrap_up_matches_the_lean_owner() {
    use gents_lean_vocab::families::completion_wrap_up_summary_at_limit as family;

    let agent = agent_with_retry(CompletionRetryProfileFields::default());
    family::replay::<ModelScope>(|input| {
        loop_config(
            &agent,
            "preamble".to_string(),
            0,
            CaptureScopeKind::from(*input),
        )
        .summary_at_limit
    });
}

#[test]
fn service_tier_loop_config_follows_the_lean_model() {
    gents_lean_vocab::families::contracts_service_tier_loop_config::replay(|input| {
        let family = BackendProviderKind::parse_optional(Some(&input.family)).expect("Lean family");
        let tier: Option<gents_inference::resolved::ServiceTier> =
            serde_json::from_value(serde_json::to_value(&input.requested).unwrap())
                .expect("Lean tier");
        let wire = match input.openai_wire_api.as_str() {
            "responses" => gents_loop::openai_wire::OpenAiWireApi::Responses,
            "chat_completions" => gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
            other => panic!("unknown modeled OpenAI wire {other}"),
        };
        let mut agent = agent_with_retry(Default::default());
        agent.backend_provider_kind = family;
        agent.openai_wire_api = wire;
        agent.service_tier = tier;
        let config = loop_config(&agent, "preamble".into(), 0, CaptureScopeKind::Inference);
        let request = gents_loop::provider::completion::CompletionRequest {
            chat_history: vec![
                gents_protocol::message::Message::system("preamble"),
                gents_protocol::message::Message::user("hi"),
            ],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            tool_choice: None,
            additional_params: config.additional_params.clone(),
            output_schema: None,
        };
        let body = config
            .provider_input_counter
            .project_body(&request)
            .expect("provider body");
        gents_lean_vocab::families::contracts_service_tier_loop_config::ServiceTierWire {
            wire: body
                .get("service_tier")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        }
    });
}

/// The family names a loop scope by its production label, which is not the
/// Rust variant's snake_case name.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
enum ModelScope {
    #[serde(rename = "inference")]
    Inference,
    #[serde(rename = "compaction")]
    Compaction,
    #[serde(rename = "compaction_fallback")]
    CompactionFallback,
    #[serde(rename = "title")]
    Title,
    #[serde(rename = "oneshot")]
    OneShot,
    #[serde(rename = "access_review")]
    AccessReview,
    #[serde(rename = "recap")]
    Recap,
}

impl From<ModelScope> for CaptureScopeKind {
    fn from(scope: ModelScope) -> Self {
        match scope {
            ModelScope::Inference => Self::Inference,
            ModelScope::Compaction => Self::Compaction,
            ModelScope::CompactionFallback => Self::CompactionFallback,
            ModelScope::Title => Self::Title,
            ModelScope::OneShot => Self::OneShot,
            ModelScope::AccessReview => Self::AccessReview,
            ModelScope::Recap => Self::Recap,
        }
    }
}

fn calibration_accounting(estimator: &str, estimated: usize, ratio: Option<u64>) -> String {
    serde_json::json!({
        "accounting_version": gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
        "history_stubbing": {"stubbed_results": 0, "original_bytes": 0, "stub_bytes": 0},
        "estimator": estimator,
        "components": {"messages": estimated, "documents": 0, "tool_schemas": 0,
            "additional_parameters": 0, "output_schema": 0},
        "estimated_input_tokens": estimated,
        "raw_estimated_input_tokens": ratio.map(|_| estimated),
        "input_calibration_basis_points": ratio,
        "context_window": 1_000_000,
        "compaction_threshold_basis_points": 7_500,
        "compaction_threshold_tokens": 750_000,
        "compaction_reason": "below_threshold",
    })
    .to_string()
}

#[nuclei::test]
async fn session_calibration_seeds_from_durable_inference_calls() {
    let signed_home = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("completion-session-calibration").await,
        "completion-session-calibration",
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, owner) = signed_home.into_parts();
    let node = db.node.clone();
    let agent = agent_with_binding(
        db.node_identity.clone(),
        &binding,
        CompletionRetryProfileFields::default(),
    );
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(&agent.agent_did).unwrap(),
        agent.agent_identity.as_ref(),
    )
    .unwrap();
    let other_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        db.node_identity.as_ref(),
        &identity::Did::new(user.did()).unwrap(),
    )
    .await
    .unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        db.node_identity.did(),
        "Other calibration agent",
        &other_binding,
        &owner,
    )
    .await;
    let other =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &other_binding)
            .unwrap();
    let other_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(other.did()).unwrap(),
        other.as_ref(),
    )
    .unwrap();
    let did = agent.node_did().to_string();
    let session = "session-calibration";
    let mut sessions = Vec::new();
    for session_id in [session, "other-session"] {
        let create = gents_session::request::lifecycle::build_signed_reserved_client_request(
            &owner,
            gents_session::request::lifecycle::RequestSpec::new(
                gents_protocol::request_admission::RequestPurpose::Normal,
                gents_session::request::lifecycle::RequestIdentity {
                    request_id: format!("seed-{session_id}"),
                    node_did: did.clone(),
                    requester_did: Some(user.did().into()),
                    agent_did: agent.agent_did.clone(),
                    session_id: session_id.into(),
                    content: "calibration".into(),
                    execution_origin:
                        gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                    created_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                },
                gents_protocol::request_admission::AgentRequestAdmissionRecord::client(user.did()),
            ),
            gents_session::request::lifecycle::RequestSigner::Identity(&user),
        )
        .await
        .unwrap();
        sessions.push(create.session_doc_id.unwrap());
    }
    owner
        .add_actor_relationship(
            "AgentSession",
            &sessions[0],
            "working_agent",
            &identity::Did::new(other.did()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        context_calibration_for_session(&access, &agent, &did, session)
            .await
            .ratio_basis_points(),
        crate::turn::provider_input::budget::UNIT_INPUT_RATIO_BASIS_POINTS,
        "an unobserved OpenAI-compatible session starts unscaled"
    );
    let estimator = crate::turn::provider_input::ProviderInputProfile::resolve(
        agent.backend_provider_kind,
        agent.openai_wire_api,
    )
    .estimator_name();
    let own = agent.agent_did.as_str();
    for (index, (agent_did, session_id, queued_at, prompt, cached, ratio)) in [
        (own, session, "2026-10-28T10:00:00Z", 15_000, 0, None),
        (own, session, "2026-10-28T11:00:00Z", 12_500, 0, None),
        (
            own,
            "other-session",
            "2026-10-28T12:00:00Z",
            30_000,
            0,
            None,
        ),
        (
            own,
            session,
            "2026-10-28T09:00:00Z",
            11_000,
            0,
            Some(19_000),
        ),
        (own, session, "2026-10-28T13:00:00Z", 2, 100_000, None),
        (
            other.did(),
            session,
            "2026-10-28T14:00:00Z",
            30_000,
            0,
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let session_doc_id = if session_id == session {
            &sessions[0]
        } else {
            &sessions[1]
        };
        let accounting = escape_graphql_string(&calibration_accounting(estimator, 10_000, ratio));
        let escaped_agent_did = escape_graphql_string(agent_did);
        let escaped_session_id = escape_graphql_string(session_id);
        let seed = format!(
            r#"mutation {{
            create_InferenceCall(input: {{
                _filed_underID: "{session_doc_id}"
                call_id: "calibration-{index}"
                runtime_instance_id: "runtime-calibration"
                request_id: "req-calibration"
                request_doc_id: "doc-calibration-{index}"
                session_id: "{escaped_session_id}"
                model_name: "{model}"
                call_seq: {index}
                backend_id: "backend-calibration"
                agent_did: "{escaped_agent_did}"
                node_did: "{did}"
                call_kind: "inference"
                attempt: 1
                call_state: "completed"
                queued_at: "{queued_at}"
                prompt_tokens: {prompt}
                completion_tokens: 10
                cached_input_tokens: {cached}
                cache_creation_input_tokens: 0
                usage_completeness: "complete"
                queue_depth_at_enqueue: 0
                controller_generation: 1
                backend_config_fingerprint: "fp"
                context_accounting_json: "{accounting}"
            }}) {{ _docID }}
        }}"#,
            model = escape_graphql_string(&agent.model_name),
            did = escape_graphql_string(&did),
        );
        let writer = if agent_did == other.did() {
            &other_access
        } else {
            &access
        };
        writer
            .transact_write("test.calibration_call", |txn| {
                let seed = &seed;
                Box::pin(async move {
                    let response = txn.execute(seed).await?;
                    let doc_id = gents_store::graphql::created_doc_id(&response, "InferenceCall")?;
                    txn.add_resource_relationship(
                        "InferenceCall",
                        &doc_id,
                        "parent",
                        "sessions",
                        session_doc_id,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }
    assert_eq!(
        context_calibration_for_session(&access, &agent, &did, session)
            .await
            .ratio_basis_points(),
        15_000,
        "the maximum of this agent's usable calls in the session, not another session's, \
         another agent's or an older build's"
    );
    assert_eq!(
        context_calibration_for_session(&access, &agent, &did, session)
            .await
            .anchor(),
        Some(crate::turn::provider_input::budget::ContextAnchor {
            input_tokens: 12_500,
            output_tokens: 10,
            estimated_input_tokens: 10_000,
        }),
        "its provider count anchors the next request; another agent's newer call does not"
    );
    let first = context_calibration_for_session(&access, &agent, &did, session).await;
    let second = context_calibration_for_session(&access, &agent, &did, session).await;
    first.observe(40_000, 10_000);
    first.invalidate_anchor();
    assert_eq!(
        (second.ratio_basis_points(), second.anchor().is_some()),
        (15_000, true),
        "each request seeds its own calibration; one request's observations never reach another's"
    );
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn generated_reasoning_profile_params_preserve_the_provider_wire_contract() {
    gents_lean_vocab::families::runtime_completion_parameters_reasoning_profile_params::replay(
        |input| {
            let kind = BackendProviderKind::parse_optional(Some(&input.provider)).unwrap();
            let wire = if input.responses {
                OpenAiWireApi::Responses
            } else {
                OpenAiWireApi::ChatCompletions
            };
            let effort = input
                .effort
                .as_deref()
                .map(|value| serde_json::from_value(serde_json::json!(value)).unwrap());
            reasoning_profile_params(kind, wire, effort)
                .map(|value| gents_lean_vocab::compact_model_json(&value))
        },
    );
}

#[test]
fn generated_request_additional_params_keep_session_cache_affinity() {
    gents_lean_vocab::families::runtime_completion_parameters_request_additional_params::replay(
        |input| {
            let mut agent = agent_with_retry(Default::default());
            agent.backend_provider_kind =
                BackendProviderKind::parse_optional(Some(&input.provider)).unwrap();
            agent.openai_wire_api = if input.responses {
                OpenAiWireApi::Responses
            } else {
                OpenAiWireApi::ChatCompletions
            };
            let mut request = request();
            request.session_id = input.session.clone();
            request.request_id = input.request.clone();
            request_additional_params(&agent, &request)
                .map(|value| gents_lean_vocab::compact_model_json(&value))
        },
    );
}

#[test]
fn generated_openai_cache_scope_params_use_the_session_before_the_request() {
    gents_lean_vocab::families::runtime_completion_parameters_openai_cache_scope_params::replay(
        |input| {
            let mut request = request();
            request.session_id = input.session.clone();
            request.request_id = input.request.clone();
            if input.responses {
                prompt_cache_key_params(&request)
            } else {
                openai_cache_scope_params(&request)
            }
            .map(|value| gents_lean_vocab::compact_model_json(&value))
        },
    );
}

#[test]
fn generated_session_calibration_seeds_compare_the_complete_observation() {
    use gents_lean_vocab::families::runtime_session_calibration_session_calibration_seed as family;
    family::replay(|input| {
        let estimator = "claude_messages_wire_json_bytes_div_4_v1";
        let rows = input
            .rows
            .iter()
            .map(|row| {
                let accounting = row.accounting.then(|| {
                    let mut value: serde_json::Value =
                        serde_json::from_str(&calibration_accounting(
                            if row.matching {
                                estimator
                            } else {
                                "another_estimator"
                            },
                            usize::try_from(row.estimated).unwrap(),
                            row.dispatched,
                        ))
                        .unwrap();
                    value["raw_estimated_input_tokens"] = serde_json::json!(row.raw);
                    value.to_string()
                });
                CalibrationCallRow {
                    prompt_tokens: row.input,
                    completion_tokens: row.output,
                    cached_input_tokens: row.cached,
                    cache_creation_input_tokens: row.created,
                    usage_completeness: Some(
                        if row.complete { "complete" } else { "partial" }.into(),
                    ),
                    context_accounting_json: accounting,
                }
            })
            .collect::<Vec<_>>();
        let seed = session_calibration_seed(&rows, estimator);
        family::Observation {
            observations: seed.observations,
            dispatched_ratio: seed.dispatched_ratio,
            anchor: seed.anchor.map(|anchor| family::Anchor {
                input_tokens: anchor.input_tokens,
                output_tokens: anchor.output_tokens,
                estimated_input_tokens: anchor.estimated_input_tokens as u64,
            }),
        }
    });
}

#[test]
fn generated_request_loop_configuration_preserves_retry_policy_and_deadline() {
    use chrono::TimeZone;
    use gents_lean_vocab::families::runtime_completion_config_loop_config_for_request as family;
    family::replay(|input| {
        let mut agent = agent_with_retry(CompletionRetryProfileFields {
            retry_max_transport: input.transport,
            retry_interactive_max: input.interactive,
            retry_max_resample: input.resample,
            retry_allow_repair: input.repair,
            retry_backoff_ms: input.delays.clone(),
            retry_max_rate_limit_wait_ms: input.max_wait,
        });
        agent.backend_provider_kind =
            BackendProviderKind::parse_optional(Some(&input.provider)).unwrap();
        agent.openai_wire_api = if input.responses {
            OpenAiWireApi::Responses
        } else {
            OpenAiWireApi::ChatCompletions
        };
        agent.sampling = SamplingConfig {
            temperature: input.temperature.map(|value| value as f64),
            top_k: input.top_k.map(|value| i64::try_from(value).unwrap()),
            max_tokens: input.max_tokens,
            ..Default::default()
        };
        let mut request = request();
        request.execution_origin = Some(input.origin.clone());
        request.session_id = input.session.clone();
        request.request_id = input.request.clone();
        request.deadline = input.deadline.map(|timestamp| {
            chrono::Utc
                .timestamp_opt(timestamp, 0)
                .unwrap()
                .to_rfc3339()
        });
        loop_config_for_request(
            &agent,
            "preamble".into(),
            &request,
            input.budget.map(AggregateTokenBudget::new),
            0,
            input.hops as u32,
        )
        .ok()
        .map(|config| family::Observation {
            delays: config
                .retry_policy
                .transport_backoff
                .iter()
                .map(|delay| delay.as_millis() as u64)
                .collect(),
            store_delays: config
                .retry_policy
                .store_transient_backoff
                .iter()
                .map(|delay| delay.as_millis() as u64)
                .collect(),
            resample: u64::from(config.retry_policy.max_resample),
            empty: u64::from(config.retry_policy.max_empty_resample),
            repair: config.retry_policy.allow_repair,
            hops: u64::from(config.retry_policy.account_hops),
            deadline: config.deadline.map(|deadline| deadline.timestamp()),
            budget: config
                .aggregate_token_budget
                .map(|budget| budget.snapshot().unwrap().limit),
            params: config
                .additional_params
                .map(|value| gents_lean_vocab::compact_model_json(&value)),
            max_wait: u64::try_from(config.retry_policy.max_rate_limit_wait.as_millis()).unwrap(),
        })
    });
}

#[test]
fn generated_reasoning_capabilities_override_untrusted_provider_parameters() {
    gents_lean_vocab::families::runtime_reasoning_capabilities_authoritative_reasoning_capabilities::replay(|input| {
        let kind = if input.messages { BackendProviderKind::ClaudeCliSubscription } else { BackendProviderKind::OpenAiCompatible };
        let params = input.params.as_ref().map(|params| serde_json::from_str(params).unwrap());
        let advertised = input.advertised.as_ref().map(|efforts| efforts.iter().map(|effort| {
            serde_json::from_value::<ReasoningEffort>(serde_json::json!(effort)).unwrap()
        }).collect::<Vec<_>>());
        authoritative_reasoning_capabilities(params, kind, advertised.as_deref()).map(|params| gents_lean_vocab::compact_model_json(&params))
    });
}
