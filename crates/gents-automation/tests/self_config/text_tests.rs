use super::*;
use gents_automation::test_support::self_config_text::*;
use gents_plugin_exec::test_support::self_config::{config, config_call, node_identity};
use gents_tools::builtin::self_config::test_support::tools_request;

#[nuclei::test]
async fn agent_selection_requires_exact_did_and_suggests_display_name() {
    let (fixture, tools) =
        authenticated_setup("agent-selection", &["node", "tools", "profile"]).await;
    let worker = fixture.install_sibling("worker-a").await;
    fixture.grant_node_reader().await;

    let missing = refused(&tools, json!({"argv": ["agent", "get", "worker-a"]})).await;
    assert!(
        missing.contains(&worker),
        "display-name lookup suggests the exact DID: {missing}"
    );
    let read = ok(&tools, json!({"argv": ["agent", "get", worker]})).await;
    assert_eq!(read["agent_did"], worker);
    let tools_read = ok(
        &tools,
        json!({"argv": ["tools", "get"], "options": {"agent": worker}}),
    )
    .await;
    assert_eq!(
        tools_read["document"]["tools_id"],
        format!("{worker}:tools")
    );
    let preview = ok(&tools, json!({"argv": ["profile", "preview"], "options": {"agent": worker}, "set": {"display_name": "Worker"}})).await;
    assert_eq!(preview["agent_did"], worker);
    assert_eq!(preview["target_id"], format!("{worker}:inference"));

    let missing = refused(
        &tools,
        json!({"argv": ["tools", "get"], "options": {"agent": "nope"}}),
    )
    .await;
    assert!(missing.contains("next_call"), "{missing}");
    let error = refused(&tools, json!({"argv": ["agent", "create"], "options": {"id": "x", "display-name": "X", "system-prompt": "p", "preset": "readonly", "profile": format!("{}:inference", fixture.agent_did())}})).await;
    assert!(error.contains("provisions a fresh agent DID"), "{error}");
}

#[nuclei::test]
async fn agent_create_with_context_id_reuses_existing_context_without_mutating_it() {
    let fixture =
        gents_automation::test_support::self_config_fixture("agent-create-context-id").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_node_reader().await;
    fixture.grant_node_administration().await;
    let tools = fixture.tools(&["node", "tools", "profile"]);
    let profile = format!("{}:inference", fixture.agent_did());

    ok(
        &tools,
        json!({"argv":["tools","create"],"target_id":"desk-tools","set":{"display_name":"Desk tools"}}),
    )
    .await;
    ok(
        &tools,
        json!({
            "argv":["context","create"],
            "target_id":"desk-live",
            "set":{
                "display_name":"Desk Template",
                "system_prompt":"Handle returns politely.",
                "tools_id":"desk-tools"
            }
        }),
    )
    .await;

    let preview = ok(
        &tools,
        json!({
            "argv":["agent","preview","create"],
            "options":{"display-name":"Returns Desk","context-id":"desk-live","profile":profile}
        }),
    )
    .await;
    assert_eq!(preview["admitted"], true, "{preview}");
    assert_eq!(preview["committed"], false, "{preview}");
    assert_eq!(preview["agent"]["context_id"], "desk-live", "{preview}");

    let created = ok(
        &tools,
        json!({
            "argv":["agent","create"],
            "options":{"display-name":"Returns Desk","context-id":"desk-live","profile":profile}
        }),
    )
    .await;
    assert_eq!(created["committed"], true, "{created}");
    assert_eq!(created["admitted"], true, "{created}");
    let created_did = created["agent_did"].as_str().expect("created agent_did");
    assert_eq!(created["agent"]["context_id"], "desk-live", "{created}");
    assert_eq!(
        created["agent"]["display_name"], "Returns Desk",
        "{created}"
    );

    let fresh_ctx_err = refused(
        &tools,
        json!({"argv":["context","get"],"target_id":format!("{created_did}:context")}),
    )
    .await;
    assert!(
        fresh_ctx_err.contains("no owned AgentContext"),
        "must not allocate a fresh <agent_did>:context: {fresh_ctx_err}"
    );

    let desk_ctx = ok(
        &tools,
        json!({"argv":["context","get"],"target_id":"desk-live"}),
    )
    .await;
    assert_eq!(
        desk_ctx["document"]["system_prompt"],
        "Handle returns politely."
    );
    assert_eq!(desk_ctx["document"]["tools_id"], "desk-tools");
    assert_eq!(desk_ctx["document"]["display_name"], "Desk Template");

    let missing_err = refused(
        &tools,
        json!({
            "argv":["agent","create"],
            "options":{"display-name":"Ghost","context-id":"no-such-context","profile":profile}
        }),
    )
    .await;
    assert!(
        missing_err.contains("missing AgentContext") && missing_err.contains("no-such-context"),
        "{missing_err}"
    );
    assert!(
        missing_err.contains(r#"["context","list"]"#),
        "missing context-id should suggest listing contexts: {missing_err}"
    );

    let blank_err = refused(
        &tools,
        json!({
            "argv":["agent","create"],
            "options":{"display-name":"Blank","context-id":"   ","profile":profile}
        }),
    )
    .await;
    assert!(
        blank_err.contains("context_id cannot be blank"),
        "{blank_err}"
    );

    for (label, extra) in [
        ("system-prompt", ("system-prompt", json!("Override."))),
        ("preset", ("preset", json!("readonly"))),
        ("root", ("root", json!("/tmp"))),
    ] {
        let mut options = serde_json::Map::from_iter([
            ("display-name".into(), json!("Conflict")),
            ("context-id".into(), json!("desk-live")),
            ("profile".into(), json!(profile)),
        ]);
        options.insert(extra.0.into(), extra.1);
        let conflict = refused(
            &tools,
            json!({"argv":["agent","create"],"options":Value::Object(options.clone())}),
        )
        .await;
        assert!(
            conflict.contains("binds an existing AgentContext unchanged"),
            "{label}: {conflict}"
        );
        let preview_conflict = ok(
            &tools,
            json!({"argv":["agent","preview","create"],"options":Value::Object(options)}),
        )
        .await;
        assert_eq!(
            preview_conflict["admitted"], false,
            "{label}: {preview_conflict}"
        );
        assert_eq!(
            preview_conflict["refusal"], "invalid_input",
            "{label}: {preview_conflict}"
        );
    }

    let clone_conflict = refused(
        &tools,
        json!({
            "argv":["agent","clone"],
            "options":{"from":fixture.agent_did(),"display-name":"CloneConflict","context-id":"desk-live","profile":profile}
        }),
    )
    .await;
    assert!(
        clone_conflict.contains("omit context-id"),
        "clone with context-id must be refused: {clone_conflict}"
    );

    let fresh = ok(
        &tools,
        json!({
            "argv":["agent","create"],
            "options":{"display-name":"Fresh","system-prompt":"Fresh prompt.","profile":profile}
        }),
    )
    .await;
    let fresh_did = fresh["agent_did"].as_str().expect("fresh agent_did");
    assert_eq!(
        fresh["agent"]["context_id"],
        format!("{fresh_did}:context"),
        "create without context-id still allocates a fresh context: {fresh}"
    );
}

#[nuclei::test]
async fn profile_receipts_name_the_default_target_and_preview_edit_means_preview() {
    let (fixture, tools) = authenticated_setup("profile-target", &["node", "profile"]).await;
    let agent_did = fixture.agent_did();
    let receipt = ok(
        &tools,
        json!({"argv":["profile","preview"],"set":{"display_name":"Mine"}}),
    )
    .await;
    assert_eq!(receipt["agent_did"], agent_did);
    assert_eq!(receipt["target_id"], format!("{agent_did}:inference"));
    let aliased = ok(
        &tools,
        json!({"argv":["profile","preview","edit"],"set":{"display_name":"Mine"}}),
    )
    .await;
    assert_eq!(aliased["committed"], false);
    assert_eq!(aliased["target_id"], format!("{agent_did}:inference"));
}

#[nuclei::test]
async fn guessed_verbs_resolve_or_name_the_working_form() {
    let (_fixture, tools) = authenticated_setup("verbs", &["node", "tools", "automation"]).await;
    let task = |verb: &[&str]| {
        let mut argv = vec!["automation"];
        argv.extend_from_slice(verb);
        argv.push("task");
        json!({"argv":argv,"target_id":"review","set":{"prompt_template":"Review."}})
    };
    for verb in [&["preview", "edit"][..], &["preview", "create"][..]] {
        let receipt = ok(&tools, task(verb)).await;
        assert_eq!(receipt["committed"], false, "{verb:?}: {receipt}");
    }
    let created = ok(&tools, task(&["create"])).await;
    assert_eq!(created["committed"], true, "{created}");
    assert_eq!(created["target_id"], "review");

    let tools_preview = ok(
        &tools,
        json!({"argv":["tools","preview","edit"],"set":{"tags":["x"]}}),
    )
    .await;
    assert_eq!(tools_preview["committed"], false);
    for argv in [
        json!(["tools", "create"]),
        json!(["tools", "preview", "create"]),
    ] {
        let error = refused(&tools, json!({"argv":argv,"set":{"tags":["x"]}})).await;
        assert!(
            error.contains("tools create requires a new document ID"),
            "{error}"
        );
    }
    let schema = refused(
        &tools,
        json!({"argv":["schema","apply","install"],"options":{"sdl":"type A { a: String }"}}),
    )
    .await;
    assert!(schema.contains("db tool"), "{schema}");
    let automation = refused(&tools, json!({"argv":["automation","apply","task"]})).await;
    assert!(
        automation.contains(r#"automation has no apply verb; use the previewed call with its target_id, options and set, removing \"preview\" from argv and putting \"edit\" in its place when no create or edit follows it"#),
        "{automation}"
    );
}

#[nuclei::test]
async fn type_errors_name_the_field_path_and_shape() {
    let (_fixture, tools) = authenticated_setup("shapes", &["tools"]).await;
    let error = refused(
        &tools,
        json!({"argv":["tools","preview"],"set":{"integrations":{"lsp":"gents-mailbox"}}}),
    )
    .await;
    assert!(
        error.contains(r#"Tools field integrations.lsp: invalid type: string \"gents-mailbox\"; expected {\"config\":\"JSON encoded as a string|null\""#),
        "{error}"
    );
    assert!(!error.contains("LspTools"), "{error}");
    let nested = refused(
        &tools,
        json!({"argv":["tools","preview"],"set":{"host":{"cli":[{"name":7}]}}}),
    )
    .await;
    assert!(
        nested.contains(r#"Tools field host.cli[0].name: invalid type: integer `7`; expected string; host-registered CLI tool name"#),
        "{nested}"
    );
}

#[nuclei::test]
async fn own_tools_refuse_a_group_set_that_silently_drops_existing_settings() {
    let fixture = gents_automation::test_support::self_config_fixture("tools-drop").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_engineer_tool_sources().await;
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    let mut grants = config(&["node", "tools"]);
    grants.agent_did = fixture.agent_did().to_owned();
    grants.preview = true;
    grants.no_lockout = true;
    let mut unguarded = grants.clone();
    unguarded.no_lockout = false;
    let setup_tools = fixture.tools_with_config(&unguarded);
    let tools = fixture.tools_with_config(&grants);
    let tools_id = format!("{}:tools", fixture.agent_did());
    for surface in ["engineer-mailbox", "worker-surface"] {
        ok(
            &setup_tools,
            json!({"argv":["datastore","create"],"target_id":surface,"set":{"display_name":surface}}),
        )
        .await;
    }
    let setup_core = fixture.core();
    setup_core
        .apply(tools_request(
            &setup_core,
            vec![
                (
                    "self_config".into(),
                    Some(json!({"enable_self_config":true,"self_config_no_lockout":true})),
                ),
                ("agents".into(), Some(json!({"enabled":true}))),
                (
                    "datastore".into(),
                    Some(json!({"enable_defra_query":true,"datastore_tool_surface_ids":["engineer-mailbox"]})),
                ),
            ],
        ))
        .await
        .unwrap();

    let partial = json!({"datastore_tool_surface_ids":["worker-surface"]});
    let error = refused(
        &tools,
        json!({"argv":["tools","preview"],"set":{"datastore":partial}}),
    )
    .await;
    assert!(
        error.contains("datastore.enable_defra_query")
            && error.contains("datastore.datastore_tool_surface_ids item \\\"engineer-mailbox\\\"")
            && error.contains("allow-drop"),
        "{error}"
    );
    let exact_error = refused(&tools, json!({"argv":["tools","preview","update"],"target_id":tools_id,"set":{"datastore":partial}})).await;
    assert!(exact_error.contains("allow-drop"), "{exact_error}");
    let exact_lockout = refused(&tools, json!({"argv":["tools","update"],"target_id":tools_id,"set":{"self_config":{"enable_self_config":false}}})).await;
    assert!(exact_lockout.contains("no-lockout"), "{exact_lockout}");
    let error = refused(
        &tools,
        json!({"argv":["tools","preview"],"set":{"self_config":{"enable_self_config":false}}}),
    )
    .await;
    assert!(error.contains("no-lockout guard"), "{error}");
    ok(
        &tools,
        json!({"argv":["tools","preview"],"set":{"datastore":{"enable_defra_query":true,"datastore_tool_surface_ids":["engineer-mailbox","worker-surface"]}}}),
    )
    .await;
    ok(
        &tools,
        json!({"argv":["tools","preview"],"options":{"allow-drop":"datastore"},"set":{"datastore":partial}}),
    )
    .await;
    ok(
        &tools,
        json!({"argv":["tools","preview"],"options":{"agent":worker},"set":{"datastore":partial}}),
    )
    .await;
}

#[nuclei::test]
async fn automation_validation_refuses_what_every_fire_would_reject() {
    let (fixture, tools) = authenticated_setup("automation-gaps", &["automation"]).await;
    fixture
        .add_collection("type GapInput { message: String reply_session_id: String }")
        .await;
    let edit = |kind: &str, id: &str, set: Value| json!({"argv":["automation","edit",kind],"target_id":id,"set":set});

    let error = refused(
        &tools,
        edit(
            "event-source",
            "missing",
            json!({"source_collection":"NoSuchCollection"}),
        ),
    )
    .await;
    assert!(error.contains("not an installed collection"), "{error}");
    let error = refused(
        &tools,
        edit(
            "event-source",
            "grouped",
            json!({"source_collection":"GapInput","correlation_field":"message","group":"{\"expected_count\":2}"}),
        ),
    )
    .await;
    assert!(
        error.contains("field \\\"group\\\" holds a JSON string; send a native JSON object"),
        "{error}"
    );
    let error = refused(
        &tools,
        edit(
            "event-source",
            "input",
            json!({"source_collection":"GapInput","filter":{"message":{"_eq":"x"}}}),
        ),
    )
    .await;
    assert!(
        error.contains("filter must be a string holding a GraphQL object literal"),
        "{error}"
    );
    let error = refused(
        &tools,
        edit(
            "event-source",
            "input",
            json!({"source_collection":"GapInput","filter":"{\"message\": {\"_eq\": \"x\"}}"}),
        ),
    )
    .await;
    assert!(error.contains("unquoted GraphQL names"), "{error}");
    ok(
        &tools,
        edit(
            "event-source",
            "input",
            json!({"source_collection":"GapInput","filter":"{message: {_ne: \"\"}}"}),
        ),
    )
    .await;

    ok(
        &tools,
        edit(
            "task",
            "work",
            json!({"prompt_template":"Do {{ doc.message }}"}),
        ),
    )
    .await;
    ok(
        &tools,
        edit(
            "trigger",
            "on-input",
            json!({"task_id":"work","source":{"kind":"event","event_source_id":"input"},"session_id_template":"{{ doc.reply_session_id }}"}),
        ),
    )
    .await;
    let error = refused(
        &tools,
        edit(
            "task",
            "work",
            json!({"prompt_template":"Do {{ doc.not_a_field }}"}),
        ),
    )
    .await;
    assert!(
        !error.contains("COUNT")
            && error.contains("doc.not_a_field")
            && error.contains("message, reply_session_id"),
        "{error}"
    );
    ok(
        &tools,
        edit(
            "task",
            "work",
            json!({"prompt_template":"Do {{ doc.message }} {{ doc.priority | default('normal') }}"}),
        ),
    )
    .await;
    let error = refused(
        &tools,
        edit(
            "trigger",
            "on-input",
            json!({"session_id_template":"{{ doc.session }}"}),
        ),
    )
    .await;
    assert!(error.contains("doc.session"), "{error}");

    ok(
        &tools,
        edit(
            "schedule",
            "hourly",
            json!({"cadence":{"kind":"interval","interval_secs":3600}}),
        ),
    )
    .await;
    ok(
        &tools,
        edit("task", "tick", json!({"prompt_template":"Tick"})),
    )
    .await;
    let error = refused(&tools, edit("trigger", "hourly-tick", json!({"task_id":"tick","source":{"kind":"schedule","schedule_id":"hourly"},"concurrency":"queued_serial"}))).await;
    assert!(error.contains("explicit session_id_template"), "{error}");
    ok(
        &tools,
        edit(
            "trigger",
            "hourly-tick",
            json!({"task_id":"tick","source":{"kind":"schedule","schedule_id":"hourly"}}),
        ),
    )
    .await;
    ok(
        &tools,
        edit(
            "trigger",
            "hourly-tick",
            json!({"session_id_template":"abc-session","concurrency":"queued_serial"}),
        ),
    )
    .await;
    let error = refused(
        &tools,
        edit(
            "trigger",
            "hourly-tick",
            json!({"session_id_template":"{{ doc.session }}"}),
        ),
    )
    .await;
    assert!(error.contains("doc"), "{error}");
    ok(
        &tools,
        edit(
            "trigger",
            "hourly-tick",
            json!({"session_id_template":null,"concurrency":null}),
        ),
    )
    .await;
}

#[nuclei::test]
async fn execution_deadlines_are_bounded_where_a_claim_can_represent_them() {
    let (_fixture, tools) = authenticated_setup("deadline", &["profile"]).await;
    let create = |deadline: i64| json!({"argv":["execution","preview","create"],"target_id":"long","set":{"deadline_duration_secs":deadline}});
    let error = refused(&tools, create(i64::MAX)).await;
    assert!(error.contains("at most 3153600000"), "{error}");
    ok(&tools, create(gents_documents::MAX_DEADLINE_DURATION_SECS)).await;
}

#[nuclei::test]
async fn help_is_layered_and_its_recipes_run_as_written() {
    let (fixture, tools) = authenticated_setup(
        "recipes",
        &["node", "agent", "tools", "profile", "automation"],
    )
    .await;
    let owner = fixture.node_did();
    let agent = fixture.agent_did();
    let backend = format!("{agent}:backend");
    fixture.grant_agent_schema().await;
    fixture.grant_node_administration().await;
    let root = fixture.admitted_workspace_root().await;
    let index = config_call(&tools, &["help"]).await.unwrap();
    assert!(index.len() < 2_000, "help index is {} chars", index.len());
    for resource in [
        "get",
        "agent",
        "tools",
        "datastore",
        "agent-target",
        "profile",
        "execution",
        "automation",
        "cleanup",
        "skill",
        "discovery",
        "validate",
    ] {
        let page = config_call(&tools, &["help", resource]).await.unwrap();
        assert!(page.starts_with(&format!("{resource}: ")), "{page}");
        assert!(page.contains("\nNext: "), "{resource}: {page}");
        assert!(!page.contains("config_execution") && !page.contains("config resources."));
        assert!(
            page.len() <= 2_600,
            "{resource} help is {} chars",
            page.len()
        );
    }
    for alias in ["task", "trigger", "event-source", "agent"] {
        config_call(&tools, &["help", alias])
            .await
            .unwrap_or_else(|error| panic!("{alias}: {error}"));
    }

    let mut created_agent: Option<String> = None;

    for resource in ["agent", "execution", "datastore", "automation", "profile"] {
        for (title, steps) in command::help::recipes(resource) {
            for (call, _) in steps {
                let mut text = call
                    .to_string()
                    .replace("<BACKEND_ID>", &backend)
                    .replace("<AGENT_DID>", agent)
                    .replace("<MODEL>", "test-model")
                    .replace("<PROMPT>", "Lead the work.")
                    .replace("<DID>", owner)
                    .replace("<ROOT>", &root);
                if text.contains("<CREATED_AGENT_DID>") {
                    text = text.replace(
                        "<CREATED_AGENT_DID>",
                        created_agent
                            .as_deref()
                            .expect("the previous create receipt supplied an Agent DID"),
                    );
                }
                let call: Value = serde_json::from_str(&text).unwrap();
                let creates_agent = call["argv"] == json!(["agent", "create"]);
                let result = if call["tool"] == "db" {
                    let args = call["args"].clone();
                    let db_tool =
                        gents_tools::builtin::db::DbTool::for_schema(fixture.schema_tool());
                    let preview = Tool::call(
                        &db_tool,
                        serde_json::from_value(args).unwrap(),
                        &gents_loop::tool::ToolCallEnvelope::default(),
                    )
                    .await
                    .unwrap();
                    let preview: Value = serde_json::from_str(&preview).unwrap();
                    let applied = Tool::call(
                        &db_tool,
                        serde_json::from_value(preview["next_call"]["args"].clone()).unwrap(),
                        &gents_loop::tool::ToolCallEnvelope::default(),
                    )
                    .await
                    .unwrap();
                    serde_json::from_str(&applied).unwrap()
                } else {
                    ok(&tools, call.clone()).await
                };
                assert!(!result.is_null(), "{resource} recipe {title}");
                if creates_agent {
                    created_agent = Some(
                        result["agent_did"]
                            .as_str()
                            .expect("agent create receipt has a DID")
                            .to_owned(),
                    );
                }
            }
        }
    }
    let lead_did = created_agent.expect("agent recipe created a helper");
    let lead = ok(&tools, json!({"argv":["agent","get",lead_did]})).await;
    assert_eq!(lead["agent_did"], lead_did);
}

#[nuclei::test]
async fn results_put_the_answer_first_and_execution_metadata_last() {
    let (_fixture, tools) = authenticated_setup("key-order", &["node", "profile"]).await;
    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .unwrap();
    let order = |text: &str, keys: &[&str]| {
        let positions = keys
            .iter()
            .map(|key| {
                text.find(&format!("\"{key}\""))
                    .unwrap_or_else(|| panic!("{key} missing: {text}"))
            })
            .collect::<Vec<_>>();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{keys:?} out of order: {text}"
        );
    };

    let help = tool
        .call(
            json!({"argv":["help","profile"]}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert!(help.starts_with("profile: "), "{help}");

    let receipt = tool
        .call(
            json!({"argv":["profile","preview"],"set":{"display_name":"Mine"}}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    order(
        &receipt,
        &[
            "committed",
            "collection",
            "target_id",
            "agent_did",
            "changed",
            "effect",
            "config_execution",
        ],
    );
    assert!(receipt.trim_end().ends_with('}') && serde_json::from_str::<Value>(&receipt).is_ok());

    let error = match tool
        .call(json!({"argv":["profile","preview"],"options":{"agent":"nope"},"set":{"display_name":"x"}}).to_string(), &gents_loop::tool::ToolCallEnvelope::default())
        .await
    {
        Err(gents_loop::tool::ToolError::ToolCallError(error)) => error.to_string(),
        other => panic!("expected an error: {other:?}"),
    };
    order(&error, &["error", "recovery", "config_execution"]);
}

#[nuclei::test]
async fn target_id_fills_a_positional_id() {
    let (fixture, tools) = authenticated_setup("positional", &["node", "tools", "agent"]).await;
    let agent_did = fixture.agent_did();
    for args in [
        json!({"argv":["agent","get"],"target_id":agent_did}),
        json!({"argv":["agent","get",agent_did],"target_id":agent_did}),
    ] {
        let read = ok(&tools, args.clone()).await;
        assert_eq!(read["agent_did"], agent_did, "{args}");
    }
    let conflict = refused(
        &tools,
        json!({"argv":["agent","get",agent_did],"target_id":"other"}),
    )
    .await;
    assert!(
        conflict.contains(&format!(
            r#"target ID \"{agent_did}\" in argv conflicts with target_id \"other\""#
        )),
        "{conflict}"
    );
    let unsupported = refused(&tools, json!({"argv":["tools","get"],"target_id":"x"})).await;
    assert!(unsupported.contains("no owned Tools"), "{unsupported}");
    let recovered = ok(
        &tools,
        json!({"argv":["tools","get"],"options":{"agent":agent_did}}),
    )
    .await;
    assert_eq!(
        recovered["document"]["tools_id"],
        format!("{agent_did}:tools")
    );
}

#[nuclei::test]
async fn mailbox_help_states_the_identity_choice() {
    let (_fixture, tools) = authenticated_setup("mailbox-help", &["tools"]).await;
    let choice = "condition identity: one open item per stable finding, updated across requests; event identity: one item per distinct notice in a request (exact retries reuse the same item)";
    for argv in [
        json!(["help", "datastore"]),
        json!(["datastore", "create", "--help"]),
    ] {
        let help = ok(&tools, json!({"argv":argv})).await;
        let help = help.as_str().unwrap();
        assert!(help.contains(choice), "{argv}: {help}");
    }
    let page = ok(&tools, json!({"argv":["help","datastore"]})).await;
    assert!(
        page.as_str().unwrap().contains(r#"A monitor uses condition identity: {"argv":["datastore","create"],"target_id":"monitor-mailbox","options":{"mailbox":{"identity":{"mode":"condition","key":"host-health"}"#),
        "{page}"
    );
}

#[nuclei::test]
async fn unsupported_surface_mutations_point_to_scoped_tools_help() {
    let (_fixture, tools) = authenticated_setup("surface-mutation-help", &["tools"]).await;
    for kind in ["update", "delete"] {
        let failure = structured_failure(
            &tools,
            json!({"argv":["datastore","preview","create"],"target_id":"shipments",
                "set":{"entries":[{"kind":kind,"tool_name":"change_shipment",
                    "collection":"Shipment","fields":[]}]}}),
        )
        .await;
        assert_eq!(failure["config_execution"]["mutation_entered"], false);
        let recovery = failure["recovery"]["next_call"].clone();
        let help = ok(&tools, recovery).await;
        let help = help.as_str().unwrap();
        assert!(
            help.contains("Named surface entries are create, upsert or query"),
            "{help}"
        );
        assert!(
            help.contains(r#"{"argv":["tools","update","--help","datastore"]}"#),
            "{help}"
        );
    }
    let tools_help = ok(
        &tools,
        json!({"argv":["tools","update","--help","datastore"]}),
    )
    .await;
    let tools_help = tools_help.as_str().unwrap();
    assert!(tools_help.contains("enable_defra_query"), "{tools_help}");
    assert!(tools_help.contains("write_collections"), "{tools_help}");
    assert!(
        tools_help.contains("raw `db mutate` writes only"),
        "{tools_help}"
    );
    assert!(tools_help.contains("raw `db query` only"), "{tools_help}");
    assert!(
        tools_help.contains("needs neither raw grant"),
        "{tools_help}"
    );
}

#[nuclei::test]
async fn datastore_help_says_what_fill_means() {
    let (_fixture, tools) = authenticated_setup("fill-help", &["tools"]).await;
    let page = ok(&tools, json!({"argv":["help","datastore"]})).await;
    let page = page.as_str().unwrap();
    for line in [
        "fill: correlation uses the request/trigger correlation ID",
        "Omit fill for caller-supplied values",
        "omitted or empty means none",
        "active on your next top-level tool call",
        r#"Caller value: {"name":"correlation"}. Runtime ID: {"name":"request_correlation","fill":"correlation"}"#,
    ] {
        assert!(page.contains(line), "{line}\n{page}");
    }
    for argv in [
        json!(["help", "documents"]),
        json!(["help", "document"]),
        json!(["help", "docs"]),
        json!(["documents", "list"]),
    ] {
        let error = refused(&tools, json!({"argv": argv})).await;
        assert!(
            error.contains("db")
                && error.contains("query")
                && error.contains("mutate")
                && error.contains("schema"),
            "{argv}: {error}"
        );
    }
    let shapes = ok(&tools, json!({"argv":["datastore","create","--help"]})).await;
    assert!(
        shapes
            .as_str()
            .unwrap()
            .contains(r#"fill fields are runtime-filled and never model arguments (what fill means: [\"help\",\"datastore\"])"#),
        "{shapes}"
    );
}

#[nuclei::test]
async fn crud_documents_share_verbs_and_preserve_reference_and_identity_checks() {
    let (fixture, tools) = authenticated_setup(
        "crud",
        &[
            "node",
            "agent",
            "tools",
            "profile",
            "automation",
            "mcp_service",
        ],
    )
    .await;
    fixture.grant_agent_delete().await;
    let owner = fixture.node_did();
    for (resource, fields) in [
        ("sampling", json!({"temperature":0.8})),
        ("retry-policy", json!({"display_name":"Retry"})),
        ("compaction", json!({"threshold":0.8})),
        (
            "mcp-service",
            json!({"hostname":"localhost","mcp_port":9000}),
        ),
        (
            "skill",
            json!({"name":"Review","instructions":"Review carefully."}),
        ),
        ("datastore", json!({"entries":[]})),
        ("tools", json!({})),
        ("context", json!({"system_prompt":"Analyze."})),
    ] {
        let id = format!("crud-{resource}");
        let create = json!({"argv":[resource,"create"],"target_id":id,"set":fields});
        let mut preview = create.clone();
        preview["argv"] = json!([resource, "preview", "create"]);
        assert_eq!(ok(&tools, preview).await["committed"], false);
        assert!(
            refused(&tools, json!({"argv":[resource,"get"],"target_id":id}))
                .await
                .contains("no owned")
        );
        assert_eq!(ok(&tools, create.clone()).await["created"], true);
        assert!(refused(&tools, create).await.contains("already exists"));
        let changed = ok(
            &tools,
            json!({"argv":[resource,"update"],"target_id":id,"set":{"tags":["crud"]}}),
        )
        .await;
        assert_eq!(changed["created"], false);
        let document = ok(&tools, json!({"argv":[resource,"get"],"target_id":id})).await;
        assert_eq!(document["document"]["node_did"], owner);
        assert_eq!(document["document"]["tags"], json!(["crud"]));
        let inventory = ok(
            &tools,
            json!({"argv":[resource,"list"],"options":{"limit":50}}),
        )
        .await;
        assert!(inventory["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["tags"] == json!(["crud"])));
        assert!(refused(
            &tools,
            json!({"argv":[resource,"update"],"target_id":id,"set":{"node_did":"other"}})
        )
        .await
        .contains("protected"));
        assert!(refused(
            &tools,
            json!({"argv":[resource,"update"],"target_id":"absent","set":{"tags":["no"]}})
        )
        .await
        .contains("no owned"));
        let preview = ok(
            &tools,
            json!({"argv":[resource,"preview","delete"],"target_id":id}),
        )
        .await;
        let mut retag =
            json!({"argv":[resource,"update"],"target_id":id,"set":{"tags":["changed"]}});
        if resource == "tools" {
            retag["options"] = json!({"allow-drop":"tags"});
        }
        ok(&tools, retag).await;
        assert!(refused(&tools,json!({"argv":[resource,"delete"],"target_id":id,"options":{"digest":preview["plan_digest"]}})).await.contains("changed"));
        let preview = ok(
            &tools,
            json!({"argv":[resource,"preview","delete"],"target_id":id}),
        )
        .await;
        ok(&tools, preview["apply_with"].clone()).await;
        assert!(
            refused(&tools, json!({"argv":[resource,"get"],"target_id":id}))
                .await
                .contains("no owned")
        );
    }
    ok(
        &tools,
        json!({"argv":["sampling","create","selected"],"set":{"temperature":1}}),
    )
    .await;
    let profile = ok(&tools, json!({"argv":["profile","get"]})).await;
    let id = profile["document"]["profile_id"].as_str().unwrap();
    ok(
        &tools,
        json!({"argv":["profile","update"],"target_id":id,"set":{"sampling_id":"selected"}}),
    )
    .await;
    let refused_delete = ok(
        &tools,
        json!({"argv":["sampling","preview","delete","selected"]}),
    )
    .await;
    assert_eq!(refused_delete["refusal"], "still_referenced");
    assert_eq!(
        refused_delete["next_call"],
        json!({"argv":["profile","get"],"target_id":id})
    );
    let refused_delete = refused_delete["message"].as_str().unwrap().to_owned();
    assert!(
        refused_delete.contains("Deletion would leave a broken reference"),
        "{refused_delete}"
    );
    assert!(refused_delete.contains("remove or redirect the reference"));
    assert!(!refused_delete.contains("create it"));
    let before = ok(&tools, json!({"argv":["profile","get",id]})).await;
    let missing = refused(
        &tools,
        json!({"argv":["profile","update",id],"set":{"sampling_id":"missing"}}),
    )
    .await;
    assert!(missing.contains("missing"), "{missing}");
    assert_eq!(
        ok(&tools, json!({"argv":["profile","get",id]})).await,
        before
    );
}

#[nuclei::test]
async fn crud_batch_reports_partial_commits_and_stops_before_later_operations() {
    let (_fixture, tools) = authenticated_setup("crud-batch", &["profile"]).await;
    let error = refused(
        &tools,
        json!({"argv":["batch"],"options":{"operations":[
            {"argv":["sampling","create","first"],"set":{"temperature":1}},
            {"argv":["sampling","update","missing"],"set":{"temperature":0.5}},
            {"argv":["sampling","create","last"],"set":{"temperature":0.5}}
        ]}}),
    )
    .await;
    assert!(
        error.contains("earlier items") && error.contains("unattempted"),
        "{error}"
    );
    assert_eq!(
        ok(&tools, json!({"argv":["sampling","get","first"]})).await["document"]["temperature"],
        1.0
    );
    assert!(refused(&tools, json!({"argv":["sampling","get","last"]}))
        .await
        .contains("no owned"));
    let resumed = ok(
        &tools,
        json!({"argv":["batch"],"options":{"operations":[
            {"argv":["sampling","update","first"],"set":{"temperature":0.5}},
            {"argv":["sampling","create","last"],"set":{"temperature":0.5}},
            {"argv":["sampling","list"],"options":{"limit":1}}
        ]}}),
    )
    .await;
    assert_eq!(resumed["completed"], true);
    assert_eq!(resumed["results"].as_array().unwrap().len(), 3);
    assert_eq!(
        resumed["results"][2]["config_execution"]["mutation_entered"],
        false
    );
    let cursor = &resumed["results"][2]["result"]["page"]["next_cursor"];
    assert!(cursor.is_string());
    let next = ok(
        &tools,
        json!({"argv":["sampling","list"],"options":{"limit":1,"cursor":cursor}}),
    )
    .await;
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    let denied = refused(&tools,json!({"argv":["batch"],"options":{"operations":[{"argv":["mcp-service","create","denied"]}]}})).await;
    assert!(denied.contains("not granted"));
    let malformed = refused(
        &tools,
        json!({"argv":["batch"],"options":{"operations":[
            {"argv":["sampling","create","never"]}, {"argv":["batch"],"options":{"operations":[]}}
        ]}}),
    )
    .await;
    assert!(malformed.contains("no operations ran"));
    assert!(refused(&tools, json!({"argv":["sampling","get","never"]}))
        .await
        .contains("no owned"));
}

#[nuclei::test]
async fn crud_batch_refuses_experience_on_a_read() {
    let (fixture, _) = authenticated_setup("crud-batch-experience", &["profile"]).await;
    let mut grants = config(&["profile"]);
    grants.agent_did = fixture.agent_did().to_owned();
    grants.memory_enabled = true;
    let tools = fixture.tools_with_config(&grants);
    let error = refused(
        &tools,
        json!({"argv":["batch"],"options":{"operations":[
            {"argv":["profile","list"],"experience":{"new_problem":"a failure","rationale":"why"}}
        ]}}),
    )
    .await;
    assert!(
        error.contains("experience is recorded only by an edit, create, clone, disable, default or update write"),
        "{error}"
    );
    assert!(error.contains("no operations ran"), "{error}");
}

#[nuclei::test]
async fn crud_automation_keeps_strict_creation_and_selected_task_owner() {
    let (fixture, tools) = authenticated_setup("crud-routing", &["node", "automation"]).await;
    fixture.grant_agent_delete().await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    for (resource, id, fields) in [
        (
            "task",
            "job",
            json!({"prompt_template":"Reply with the result."}),
        ),
        (
            "schedule",
            "clock",
            json!({"cadence":{"kind":"interval","interval_secs":60}}),
        ),
        (
            "event-source",
            "messages",
            json!({"source_collection":"AgentRequest"}),
        ),
        (
            "trigger",
            "tick",
            json!({"task_id":"job","source":{"kind":"schedule","schedule_id":"clock"}}),
        ),
    ] {
        let create = json!({"argv":[resource,"create"],"target_id":id,"options":{"agent":worker},"set":fields});
        let mut preview = create.clone();
        preview["argv"] = json!([resource, "preview", "create"]);
        assert_eq!(ok(&tools, preview).await["committed"], false);
        ok(&tools, create.clone()).await;
        assert!(refused(&tools, create).await.contains("already exists"));
        ok(&tools,json!({"argv":[resource,"update",id],"options":{"agent":worker},"set":{"tags":["routing"]}})).await;
        assert_eq!(
            ok(&tools, json!({"argv":[resource,"get",id]})).await["document"]["tags"],
            json!(["routing"])
        );
    }
    for (resource, id) in [("task", "job"), ("trigger", "tick")] {
        let changed = ok(
            &tools,
            json!({"argv":[resource,"update",id],"set":{"tags":["inferred-owner"]}}),
        )
        .await;
        assert_eq!(changed["agent_did"], worker);
    }
    assert!(refused(
        &tools,
        json!({"argv":["task","update","job"],"options":{"agent":current},"set":{"prompt_template":"Wrong owner."}})
    )
    .await
    .contains("belongs to agent"));
    let failure = structured_failure(
        &tools,
        json!({"argv":["trigger","update","tick"],"options":{"agent":current},"set":{"tags":["wrong"]}})
    ).await;
    let message = failure["error"].as_str().unwrap();
    assert!(message.contains("selected agent"), "{failure}");
    assert!(!message.contains("\"plan\""), "{failure}");
    assert!(message.contains("separate Trigger"), "{failure}");
    ok(&tools, failure["recovery"]["next_call"].clone()).await;
    let referenced = ok(&tools, json!({"argv":["task","preview","delete","job"]})).await;
    assert_eq!(referenced["refusal"], "still_referenced", "{referenced}");
    assert!(referenced["message"].as_str().unwrap().contains("job"));
    for (resource, id) in [
        ("trigger", "tick"),
        ("task", "job"),
        ("schedule", "clock"),
        ("event-source", "messages"),
    ] {
        let preview = ok(&tools, json!({"argv":[resource,"preview","delete",id]})).await;
        ok(
            &tools,
            json!({"argv":[resource,"delete",id],"options":{"digest":preview["plan_digest"]}}),
        )
        .await;
    }
}

/// A shared-Context edit is refused by default and
/// accepted with the acknowledgement, and the receipt lists every agent.
#[nuclei::test]
async fn shared_context_edit_is_refused_by_default_and_accepted_with_acknowledgement() {
    let (fixture, tools) =
        authenticated_setup("shared-context-ack", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    // Two agents select one Context: the invoking agent and the worker.
    ok(
        &tools,
        json!({"argv":["agent","update",current],"set":{"context_id":context_id}}),
    )
    .await;

    let refusal = refused(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"set":{"system_prompt":"Shared prompt."}}),
    )
    .await;
    assert!(refusal.contains("unshared Context and Tools"), "{refusal}");
    assert!(
        refusal.contains("options.shared"),
        "the refusal must point at the acknowledgement: {refusal}"
    );
    assert!(
        refusal.contains(current) && refusal.contains(&worker),
        "the refusal must name every affected agent: {refusal}"
    );

    let receipt = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"options":{"shared":"acknowledge"},"set":{"system_prompt":"Shared prompt."}}),
    )
    .await;
    assert_eq!(receipt["committed"], true);
    assert_eq!(
        receipt["agent_did"], current,
        "the invoking referrer owns the edit"
    );
    let agents = receipt["shared"]["agents"]
        .as_array()
        .unwrap_or_else(|| panic!("receipt must list the affected agents: {receipt}"));
    let mut named = agents
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    named.sort();
    let mut expected = vec![worker.clone(), current.to_string()];
    expected.sort();
    assert_eq!(named, expected);
    let digest = receipt["shared"]["sha256"]
        .as_str()
        .unwrap_or_else(|| panic!("receipt must carry the new sha256: {receipt}"));
    assert_eq!(digest.len(), 64, "{digest}");
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()), "{digest}");

    // The edit landed for both agents, not just the caller.
    let read = ok(
        &tools,
        json!({"argv":["context","get"],"options":{"agent":worker}}),
    )
    .await;
    assert_eq!(read["document"]["system_prompt"], "Shared prompt.");
}

/// The same rule for Tools, reached through a shared Context.
#[nuclei::test]
async fn shared_tools_edit_is_refused_by_default_and_accepted_with_acknowledgement() {
    let (fixture, tools) =
        authenticated_setup("shared-tools-ack", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    let tools_id = format!("{worker}:tools");
    ok(
        &tools,
        json!({"argv":["agent","update",current],"set":{"context_id":context_id}}),
    )
    .await;

    let refusal = refused(
        &tools,
        json!({"argv":["tools","update"],"target_id":tools_id,"set":{"tags":["shared"]}}),
    )
    .await;
    assert!(refusal.contains("unshared Context and Tools"), "{refusal}");
    assert!(refusal.contains("options.shared"), "{refusal}");

    let receipt = ok(
        &tools,
        json!({"argv":["tools","update"],"target_id":tools_id,"options":{"shared":"acknowledge"},"set":{"tags":["shared"]}}),
    )
    .await;
    assert_eq!(receipt["committed"], true);
    let agents = receipt["shared"]["agents"]
        .as_array()
        .unwrap_or_else(|| panic!("receipt must list the affected agents: {receipt}"));
    assert_eq!(agents.len(), 2, "{receipt}");
    assert_eq!(
        receipt["shared"]["sha256"].as_str().map(str::len),
        Some(64),
        "{receipt}"
    );
}

/// The bound `context update` path advertised by the help page must honour
/// the acknowledgement.
#[nuclei::test]
async fn bound_context_update_honours_the_acknowledgement() {
    let (fixture, tools) = authenticated_setup("bound-ack", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    ok(
        &tools,
        json!({"argv":["agent","update",current],"set":{"context_id":context_id}}),
    )
    .await;

    // No target_id: this is the bound path, which resolves the Context from
    // the selected agent.
    let refusal = refused(
        &tools,
        json!({"argv":["agent","context","edit"],"set":{"system_prompt":"Bound prompt."}}),
    )
    .await;
    assert!(refusal.contains("unshared Context and Tools"), "{refusal}");

    let receipt = ok(
        &tools,
        json!({"argv":["agent","context","edit"],"options":{"shared":"acknowledge"},"set":{"system_prompt":"Bound prompt."}}),
    )
    .await;
    assert_eq!(receipt["committed"], true);
    let read = ok(
        &tools,
        json!({"argv":["context","get"],"options":{"agent":worker}}),
    )
    .await;
    assert_eq!(read["document"]["system_prompt"], "Bound prompt.");
}

/// The bound `context preview` path must honour it too, and write nothing.
#[nuclei::test]
async fn bound_context_preview_honours_the_acknowledgement() {
    let (fixture, tools) =
        authenticated_setup("bound-ack-preview", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    ok(
        &tools,
        json!({"argv":["agent","update",current],"set":{"context_id":context_id}}),
    )
    .await;

    let preview = ok(
        &tools,
        json!({"argv":["agent","context","preview"],"options":{"shared":"acknowledge"},"set":{"system_prompt":"Previewed prompt."}}),
    )
    .await;
    assert_eq!(preview["committed"], false);
    let read = ok(
        &tools,
        json!({"argv":["context","get"],"options":{"agent":worker}}),
    )
    .await;
    assert_ne!(read["document"]["system_prompt"], "Previewed prompt.");
}

/// The receipt's sha256 identifies the published document's content, so two
/// edits that publish the same document carry the same digest regardless of
/// the order the fields were set in.
#[nuclei::test]
async fn shared_receipt_digest_is_over_the_published_projection() {
    let (fixture, tools) = authenticated_setup("shared-digest", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    ok(
        &tools,
        json!({"argv":["agent","update",current],"set":{"context_id":context_id}}),
    )
    .await;

    let first = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"options":{"shared":"acknowledge"},"set":{"system_prompt":"Same prompt.","display_name":"Same name."}}),
    )
    .await;
    // Re-send the same values in the opposite order: the published document is
    // identical, so the digest must be too.
    let second = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"options":{"shared":"acknowledge"},"set":{"display_name":"Same name.","system_prompt":"Same prompt."}}),
    )
    .await;
    let first_digest = first["shared"]["sha256"]
        .as_str()
        .unwrap_or_else(|| panic!("receipt must carry a sha256: {first}"));
    let second_digest = second["shared"]["sha256"]
        .as_str()
        .unwrap_or_else(|| panic!("receipt must carry a sha256: {second}"));
    assert_eq!(first_digest, second_digest);
    assert_eq!(first_digest.len(), 64, "{first_digest}");
}

/// An unshared edit keeps its old receipt: no `shared` block appears.
#[nuclei::test]
async fn unshared_context_edit_receipt_has_no_shared_block() {
    let (fixture, tools) =
        authenticated_setup("unshared-receipt", &["node", "tools", "agent"]).await;
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    let receipt = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"set":{"system_prompt":"Private prompt."}}),
    )
    .await;
    assert_eq!(receipt["committed"], true);
    assert!(
        receipt.get("shared").is_none(),
        "an unshared edit must not grow a shared block: {receipt}"
    );
}

/// `options.shared` accepts only the acknowledgement, and only where it means
/// something.
#[nuclei::test]
async fn shared_option_rejects_other_values_and_other_resources() {
    let (fixture, tools) = authenticated_setup("shared-option", &["node", "tools", "agent"]).await;
    let current = fixture.agent_did();
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    let context_id = format!("{worker}:context");
    let error = refused(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"options":{"shared":"yes"},"set":{"system_prompt":"x"}}),
    )
    .await;
    assert!(error.contains("acknowledge"), "{error}");
    let error = refused(
        &tools,
        json!({"argv":["agent","update",current],"options":{"shared":"acknowledge"},"set":{"display_name":"x"}}),
    )
    .await;
    assert!(error.contains("shared applies only"), "{error}");
}

#[nuclei::test]
async fn job_block_help_topic_states_bounds_defaults_and_policy() {
    let (_fixture, tools) = authenticated_setup("job-help", &["tools"]).await;
    let page = config_call(&tools, &["help", "tools"]).await.unwrap();
    assert!(
        page.contains("integrations.plugins[].job") && page.contains("non-job verbs only"),
        "{page}"
    );
    assert!(
        page.contains(r#"["tools","update","--help","integrations"]"#),
        "{page}"
    );
    let shapes = config_call(&tools, &["tools", "edit", "--help", "integrations"])
        .await
        .unwrap();
    for detail in [
        "plugin must declare job: true",
        "max_live: 1..64; default 8",
        "max_spawns: 1..1024; default 128",
        "max_messages_per_slot: 0..16; default 4",
        "result_bytes: 1024..1048576; default 65536",
        "max_wall_secs: 60..86400; default 7200",
        "dynamic: off|check|run; default check",
        "dynamic_targets",
        "trusted_packs",
        "Tools updates require native document authorization",
    ] {
        assert!(shapes.contains(detail), "missing {detail:?}: {shapes}");
    }
}

#[nuclei::test]
async fn crud_help_exposes_parameters_for_the_named_resource_and_verb() {
    let (_fixture, tools) =
        authenticated_setup("crud-help", &["node", "tools", "profile", "automation"]).await;
    for (resource, field) in [
        ("context", "system_prompt"),
        ("sampling", "temperature"),
        ("retry-policy", "max_transport_retries"),
        ("compaction", "threshold"),
        ("task", "prompt_template"),
    ] {
        let text = config_call(&tools, &[resource, "update", "--help"])
            .await
            .unwrap();
        assert!(text.contains(field), "{text}");
    }
    let nested = config_call(&tools, &["agent", "context", "edit", "--help"])
        .await
        .unwrap();
    assert!(
        nested.contains("system_prompt") && !nested.contains("inference_profile_id"),
        "{nested}"
    );
    let delete = config_call(&tools, &["skill", "delete", "--help"])
        .await
        .unwrap();
    assert!(delete.contains("options.digest"));
    let list = config_call(&tools, &["sampling", "list", "--help"])
        .await
        .unwrap();
    assert!(list.contains("options.cursor") && list.contains("1..50"));
    for resource in [
        "session",
        "request",
        "message",
        "AgentSession",
        "AgentRequest",
    ] {
        assert!(refused(&tools, json!({"argv":[resource,"list"]}))
            .await
            .contains("unknown config resource"));
    }
}

#[nuclei::test]
async fn local_target_creation_defaults_identity_but_updates_preserve_remote_destination() {
    let (fixture, tools) = authenticated_setup("target-default", &["node", "tools"]).await;
    let owner = fixture.node_did();
    let helper = fixture.install_sibling("helper").await;
    fixture.grant_node_reader().await;
    let receipt = ok(&tools, json!({"argv":["agent-target","create"],"target_id":"local","set":{"name":"helper","agent_did":helper}})).await;
    assert_eq!(receipt["connection"]["kind"], "local");
    assert_eq!(receipt["connection"]["target_node_did"], owner);
    assert_eq!(receipt["connection"]["agent_did"], helper);
    assert_eq!(receipt["connection"]["runtime_verified"], false);
    let local = ok(&tools, json!({"argv":["agent-target","get","local"]})).await;
    assert_eq!(local["document"]["target_node_did"], owner);
    assert_eq!(local["document"]["agent_did"], helper);

    assert!(call(&tools, json!({"argv":["agent-target","create"],"target_id":"missing","set":{"name":"missing","agent_did":"does-not-exist"}})).await.is_err());
    assert!(
        call(&tools, json!({"argv":["agent-target","get","missing"]}))
            .await
            .is_err()
    );
    let (remote, remote_agent, next_agent) = nuclei::task::spawn_blocking(|| {
        (
            node_identity("remote-target-owner"),
            node_identity("remote-target-agent"),
            node_identity("remote-target-next-agent"),
        )
    })
    .await;
    let remote = remote.did();
    let remote_agent = remote_agent.did();
    let next_agent = next_agent.did();
    ok(&tools, json!({"argv":["agent-target","create"],"target_id":"remote","set":{"name":"remote","target_node_did":remote,"agent_did":remote_agent}})).await;
    let changed = ok(&tools, json!({"argv":["agent-target","update"],"target_id":"remote","set":{"description":"Remote helper"}})).await;
    assert_eq!(changed["connection"]["kind"], "remote");
    assert_eq!(changed["connection"]["target_node_did"], remote);
    assert_eq!(changed["connection"]["agent_did"], remote_agent);
    let changed = ok(&tools, json!({"argv":["agent-target","update"],"target_id":"remote","set":{"agent_did":next_agent}})).await;
    assert_eq!(changed["connection"]["target_node_did"], remote);
    assert_eq!(changed["connection"]["agent_did"], next_agent);
    assert!(call(
        &tools,
        json!({"argv":["agent-target","update"],"target_id":"remote","clear":["target_node_did"]})
    )
    .await
    .is_err());
    let retained = ok(&tools, json!({"argv":["agent-target","get","remote"]})).await;
    assert_eq!(retained["document"]["target_node_did"], remote);
}

#[nuclei::test]
async fn profile_receipt_selects_current_agent_without_changing_original_profile() {
    let (fixture, tools) =
        authenticated_setup("selection-receipt", &["node", "profile", "agent"]).await;
    let agent_did = fixture.agent_did();
    let before = ok(
        &tools,
        json!({"argv":["profile","get",format!("{agent_did}:inference")]}),
    )
    .await;
    let receipt = ok(&tools, json!({"argv":["profile","create"],"target_id":"research","set":{"backend_id":format!("{agent_did}:backend"),"model_name":"test-model"}})).await;
    assert_eq!(receipt["connection"]["agent_did"], agent_did);
    assert_eq!(
        receipt["connection"]["selected_profile_id"],
        format!("{agent_did}:inference")
    );
    assert_eq!(receipt["connection"]["selected"], false);
    ok(&tools, receipt["connection"]["select_with"].clone()).await;
    let changed = ok(&tools, json!({"argv":["profile","update"],"target_id":"research","set":{"display_name":"Research"}})).await;
    assert_eq!(changed["connection"]["selected"], true);
    assert!(changed["connection"].get("select_with").is_none());
    let after = ok(
        &tools,
        json!({"argv":["profile","get",format!("{agent_did}:inference")]}),
    )
    .await;
    assert_eq!(before["document"], after["document"]);
}

#[nuclei::test]
async fn config_usage_errors_return_executable_resource_verb_recovery() {
    let (fixture, tools) =
        authenticated_setup("usage-recovery", &["node", "tools", "automation", "agent"]).await;
    let agent_did = fixture.agent_did();
    for args in [
        json!({"argv":["get"],"target_id":agent_did}),
        json!({"argv":["get",agent_did]}),
        json!({"argv":["trigger","state","t"]}),
        json!({"argv":["schema","list"]}),
        json!({"argv":["agent","clone",agent_did]}),
        json!({"argv":["agent","clone"],"options":{"source":agent_did}}),
    ] {
        let failure = structured_failure(&tools, args).await;
        assert_eq!(failure["config_execution"]["mutation_entered"], false);
        let recovery = &failure["recovery"]["next_call"];
        assert_ne!(recovery["argv"][0], "get");
        if failure["recovery"]["tool"] == "db" {
            let db_tool = gents_tools::builtin::db::DbTool::for_schema(fixture.schema_tool());
            Tool::call(
                &db_tool,
                serde_json::from_value(recovery.clone()).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        } else {
            ok(&tools, recovery.clone()).await;
        }
    }
    let failure = structured_failure(
        &tools,
        json!({"argv":["batch"],"options":{"operations":[{"argv":["get",agent_did]}]}}),
    )
    .await;
    ok(
        &tools,
        failure["batch"]["results"][0]["recovery"]["next_call"].clone(),
    )
    .await;
}

#[nuclei::test]
async fn options_written_into_argv_return_the_corrected_call() {
    let (_fixture, tools) = authenticated_setup("options-in-argv", &["automation"]).await;
    for (args, expected) in [
        (
            json!({"argv":["task","list","options.limit","1"]}),
            json!({"argv":["task","list"],"options":{"limit":"1"}}),
        ),
        (
            json!({"argv":["task","list","options.limit=1"],"options":{"cursor":"a"}}),
            json!({"argv":["task","list"],"options":{"cursor":"a","limit":"1"}}),
        ),
    ] {
        let failure = structured_failure(&tools, args).await;
        assert!(failure.to_string().contains("options object"), "{failure}");
        let recovery = &failure["recovery"]["next_call"];
        assert_eq!(recovery, &expected);
        ok(&tools, recovery.clone()).await;
    }
}

#[nuclei::test]
async fn saved_config_audit_is_node_scoped_and_does_not_require_preview() {
    let (fixture, tools) = authenticated_setup("audit-scope", &["node"]).await;
    let foreign = nuclei::task::spawn_blocking(|| node_identity("audit-foreign")).await;
    let access = fixture.user_access();
    gents_documents::test_support::bootstrap_signed_test_node(access, foreign.did()).await;
    let node_response = access
        .execute(&format!(
            r#"{{ Node(filter: {{node_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(foreign.did()),
        ))
        .await
        .unwrap();
    let foreign_node = node_response["data"]["Node"][0]["_docID"].as_str().unwrap();
    let foreign_did = foreign.did().to_owned();
    let created = access.transact_write("test.audit.foreign", |txn| {
        let foreign_did = &foreign_did;
        Box::pin(async move {
            txn.execute_client_signed_create(
                "mutation($input: AgentContextMutationInputArg!) { create_AgentContext(input: $input) { _docID } }",
                &json!({"input": {"node_did": foreign_did, "context_id": "foreign-context", "tools_id": "missing-foreign-tools"}}),
                gents_protocol::schemas::AGENT_CONTEXT,
            ).await
        })
    }).await.unwrap();
    let foreign_doc = gents_store::graphql::created_doc_id(&created, "AgentContext").unwrap();
    access
        .add_resource_relationship(
            "AgentContext",
            &foreign_doc,
            "parent",
            "nodes",
            foreign_node,
        )
        .await
        .unwrap();
    let valid = ok(&tools, json!({"argv":["validate"]})).await;
    assert_eq!(valid["valid"], true, "{valid}");
    assert_eq!(valid["collections"]["AgentContext"], 1);
    assert!(!valid.to_string().contains("foreign-context"));
    for (categories, allowed) in [(&["node"][..], true), (&["tools"][..], false)] {
        let mut grants = config(categories);
        grants.agent_did = fixture.agent_did().to_owned();
        grants.preview = false;
        let tools = fixture.tools_with_config(&grants);
        assert_eq!(
            call(&tools, json!({"argv":["validate"]})).await.is_ok(),
            allowed
        );
        let help = ok(&tools, json!({"argv":["help"]})).await;
        assert_eq!(help.as_str().unwrap().contains("  validate:"), allowed);
        assert!(!help.as_str().unwrap().contains("  plan:"));
    }
    assert!(call(
        &tools,
        json!({"argv":["validate"],"set":{"display_name":"ignored"}})
    )
    .await
    .is_err());
    let profile_id = format!("{}:inference", fixture.agent_did());
    fixture
        .update_signed_configuration(
            gents_store::collection::Collection::InferenceProfile,
            &profile_id,
            json!({"backend_id": "missing-backend"}),
        )
        .await;
    let invalid = ok(&tools, json!({"argv":["validate"]})).await;
    assert_eq!(invalid["valid"], false);
    assert_eq!(invalid["errors"][0]["collection"], "InferenceProfile");
    assert!(invalid["errors"][0].get("inspect_with").is_none());
}

#[nuclei::test]
async fn config_error_recovery_is_executable_for_single_and_batch_calls() {
    let (fixture, tools) = authenticated_setup(
        "error-guidance",
        &["node", "tools", "profile", "automation", "agent"],
    )
    .await;
    let agent_did = fixture.agent_did();
    let before = ok(&tools, json!({"argv":["agent","get"]})).await;
    for args in [
        json!({"argv":["agent","create"],"set":{"display_name":"Helper"}}),
        json!({"argv":["context","get"],"target_id":"absent-context"}),
        json!({"argv":["tools","update"],"target_id":"absent-tools","set":{"display_name":"Missing"}}),
        json!({"argv":["tools","preview","update"],"target_id":"absent-tools","set":{"display_name":"Missing"}}),
        json!({"argv":["task","preview","remove","absent-task"]}),
        json!({"argv":["tools","update"],"set":{"bash":{}}}),
        json!({"argv":["agent","update"],"target_id":agent_did,"set":{"creation_nonce":"forged"}}),
    ] {
        let failure = structured_failure(&tools, args.clone()).await;
        let recovery = failure["recovery"]["next_call"].clone();
        assert!(recovery.is_object(), "{failure}");
        ok(&tools, recovery.clone()).await;
        let batch = structured_failure(&tools, json!({"argv":["batch"],"options":{"operations":[args, {"argv":["agent","update"],"target_id":agent_did,"set":{"display_name":"must not execute"}}]}})).await;
        assert_eq!(batch["batch"]["failed_index"], 0);
        assert_eq!(batch["batch"]["unattempted"], 1);
        assert_eq!(
            batch["batch"]["results"][0]["recovery"]["next_call"],
            recovery
        );
        ok(
            &tools,
            batch["batch"]["results"][0]["recovery"]["next_call"].clone(),
        )
        .await;
    }
    let after = ok(&tools, json!({"argv":["agent","get"]})).await;
    assert_eq!(
        before, after,
        "failed calls and recovery reads must preserve configuration"
    );
}

#[nuclei::test]
async fn trigger_decode_errors_name_the_nested_field_and_offer_working_help() {
    let (_fixture, tools) = authenticated_setup("nested-guidance", &["node", "automation"]).await;
    ok(&tools, json!({"argv":["task","create"],"target_id":"inspect","set":{"prompt_template":"Inspect the input"}})).await;
    let failure = structured_failure(&tools, json!({"argv":["trigger","create"],"target_id":"inspect-trigger","set":{"task_id":"inspect","source":{"event_source_id":"input"}}})).await;
    let error = failure["error"].as_str().unwrap();
    assert!(
        error.contains("source") && error.contains("kind"),
        "{failure}"
    );
    let help = ok(&tools, failure["recovery"]["next_call"].clone()).await;
    assert!(help.as_str().unwrap().contains("kind"), "{help}");
    let saved = ok(&tools, json!({"argv":["trigger","list"]})).await;
    assert!(
        saved["items"].as_array().unwrap().is_empty(),
        "invalid trigger was not published"
    );
}

#[nuclei::test]
async fn delete_recovery_previews_the_same_resource_before_committing() {
    let (fixture, tools) = authenticated_setup("delete-recovery", &["node", "automation"]).await;
    fixture.grant_agent_delete().await;
    ok(&tools, json!({"argv":["task","create"],"target_id":"disposable","set":{"prompt_template":"Review the input"}})).await;
    let failure = structured_failure(
        &tools,
        json!({"argv":["task","delete"],"target_id":"disposable"}),
    )
    .await;
    assert_eq!(
        failure["recovery"]["next_call"],
        json!({"argv":["task","preview","delete"],"target_id":"disposable"})
    );
    let preview = ok(&tools, failure["recovery"]["next_call"].clone()).await;
    ok(
        &tools,
        json!({"argv":["task","get"],"target_id":"disposable"}),
    )
    .await;
    ok(&tools, preview["apply_with"].clone()).await;
    assert!(call(
        &tools,
        json!({"argv":["task","get"],"target_id":"disposable"})
    )
    .await
    .is_err());
}

#[nuclei::test]
async fn composition_help_and_field_placement_match_the_accepted_calls() {
    let (fixture, tools) = authenticated_setup(
        "composition-help",
        &["node", "tools", "profile", "automation", "agent"],
    )
    .await;
    let agent_did = fixture.agent_did();
    let bound = ok(
        &tools,
        json!({"argv":["context","get"],"options":{"agent":agent_did}}),
    )
    .await;
    let exact = ok(
        &tools,
        json!({"argv":["context","get"],"target_id":bound["document"]["context_id"]}),
    )
    .await;
    assert_eq!(bound["document"], exact["document"]);
    for call in [
        json!({"argv":["execution","create"],"target_id":"limits","options":{"display_name":"Limits"}}),
        json!({"argv":["context","update"],"target_id":"absent-context","set":{"system-prompt":"Instructions"}}),
        json!({"argv":["agent","create"],"target_id":"helper","options":{"display-name":"Helper"}}),
    ] {
        let error = structured_failure(&tools, call).await;
        ok(&tools, error["recovery"]["next_call"].clone()).await;
    }
    for verb in ["create", "clone"] {
        let help = ok(&tools, json!({"argv":["agent",verb,"--help"]})).await;
        let help = help.as_str().unwrap();
        assert!(help.contains("ID is allocated"), "{help}");
        assert!(help.contains("WorkspaceRoot access"), "{help}");
        assert!(help.contains("host_root_access"), "{help}");
        assert!(help.contains("Never widen your own Tools"), "{help}");
        assert!(
            !help.contains("Agent fields") && !help.contains("AgentContext fields"),
            "{help}"
        );
    }
    let help = ok(&tools, json!({"argv":["tools","update","--help"]}))
        .await
        .to_string();
    assert!(help.contains("Do not combine them"), "{help}");
    let root_help = ok(&tools, json!({"argv":["help","tools"]})).await;
    let root_help = root_help.as_str().unwrap();
    assert!(
        root_help.contains("Only a User (the Node owner or an administrator)"),
        "{root_help}"
    );
    assert!(
        root_help.contains(
            "gents config workspace-root grant-reader --path PUBLISHED_ROOT --agent-did AGENT_DID"
        ),
        "{root_help}"
    );
    // An Agent never manages WorkspaceRoot readers, so help must not steer it to policy.
    assert!(
        !root_help.contains("policy grant --collection WorkspaceRoot"),
        "{root_help}"
    );
    let error = structured_failure(&tools, json!({"argv":["execution","create"],"target_id":"limits","options":{"display_name":"Limits"}})).await;
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("set.display_name"),
        "{error}"
    );
    ok(
        &tools,
        json!({"argv":["execution","create"],"target_id":"limits","set":{"display_name":"Limits"}}),
    )
    .await;
    let error = structured_failure(&tools, json!({"argv":["event-source","create"],"target_id":"source","set":{"concurrency":"parallel"}})).await;
    assert!(
        error["error"].as_str().unwrap().contains("Trigger"),
        "{error}"
    );
}

#[nuclei::test]
async fn saved_config_audit_checks_selected_schema_fields_and_accepts_updates() {
    let (fixture, tools) = authenticated_setup("saved-schema-audit", &["node", "tools"]).await;
    fixture.grant_engineer_tool_sources().await;
    fixture
        .add_collection("type AuditRecord { message: String }")
        .await;
    let tools_id = format!("{}:tools", fixture.agent_did());
    let entries = json!([
        {"kind":"create","tool_name":"write_audit_record","collection":"AuditRecord","description":"Write a record","fields":[{"name":"message","required":true},{"name":"correlation","fill":"correlation"}]},
        {"kind":"query","tool_name":"find_audit_records","collection":"AuditRecord","description":"Read records","fields":["message","missing_projection"],"filter_fields":[{"name":"missing_filter"}]}
    ]);
    ok(
        &tools,
        json!({"argv":["datastore","create","audit"],"set":{"entries":entries}}),
    )
    .await;
    assert_eq!(
        ok(&tools, json!({"argv":["validate"]})).await["valid"],
        true
    );
    ok(&tools, json!({"argv":["tools","update",tools_id],"set":{"datastore":{"datastore_tool_surface_ids":["audit"]}}})).await;
    let before = ok(&tools, json!({"argv":["datastore","get","audit"]})).await;
    let invalid = ok(&tools, json!({"argv":["validate"]})).await;
    assert_eq!(invalid["valid"], false, "{invalid}");
    assert_eq!(invalid["committed"], false);
    let errors = invalid["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{invalid}");
    assert!(errors[0]["error"]
        .as_str()
        .unwrap()
        .contains("field `correlation` is absent from `AuditRecord`"));
    assert!(errors[1]["error"]
        .as_str()
        .unwrap()
        .contains("missing_projection"));
    assert_eq!(errors[0]["tool_name"], "write_audit_record");
    ok(&tools, errors[0]["inspect_with"].clone()).await;
    assert_eq!(
        before,
        ok(&tools, json!({"argv":["datastore","get","audit"]})).await
    );
    let corrected = json!([
        {"kind":"create","tool_name":"write_audit_record","collection":"AuditRecord","description":"Write a record","fields":[{"name":"message","required":true}]},
        {"kind":"query","tool_name":"find_audit_records","collection":"AuditRecord","description":"Read records","fields":["message"],"filter_fields":[{"name":"missing_filter"}]}
    ]);
    ok(
        &tools,
        json!({"argv":["datastore","update","audit"],"set":{"entries":corrected}}),
    )
    .await;
    let invalid = ok(&tools, json!({"argv":["validate"]})).await;
    assert!(invalid["errors"][0]["error"]
        .as_str()
        .unwrap()
        .contains("missing_filter"));
    let mut corrected = corrected;
    corrected[1]["filter_fields"] = json!([{"name":"message"}]);
    ok(
        &tools,
        json!({"argv":["datastore","update","audit"],"set":{"entries":corrected}}),
    )
    .await;
    assert_eq!(
        ok(&tools, json!({"argv":["validate"]})).await["valid"],
        true
    );
}

#[nuclei::test]
async fn receipts_summarize_long_text_by_length_and_sha256() {
    let (fixture, tools) = authenticated_setup("long-prompt", &["node", "tools", "agent"]).await;
    let worker = fixture.install_sibling("worker").await;
    fixture.grant_node_reader().await;
    fixture.grant_sibling_configuration(&worker).await;
    let context_id = format!("{worker}:context");
    let prompt = "Review the deployment notes before each change.\n".repeat(100);
    let receipt = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"set":{"system_prompt":prompt}}),
    )
    .await;
    let change = &receipt["changed"][0];
    assert_eq!(change["field"], "system_prompt");
    assert_eq!(change["to"]["chars"], prompt.chars().count());
    use sha2::{Digest, Sha256};
    assert_eq!(
        change["to"]["sha256"],
        format!("{:x}", Sha256::digest(&prompt))
    );
    assert!(!receipt.to_string().contains(&prompt[..200]));
    let read = ok(
        &tools,
        json!({"argv":["context","get"],"target_id":context_id}),
    )
    .await;
    assert!(read.to_string().contains("Review the deployment notes"));
    let short = ok(
        &tools,
        json!({"argv":["context","update"],"target_id":context_id,"set":{"system_prompt":"Review clearly."}}),
    )
    .await;
    assert_eq!(short["changed"][0]["to"], "Review clearly.");
    assert_eq!(
        change["to"]["sha256"],
        short["changed"][0]["from"]["sha256"]
    );
}

#[nuclei::test]
async fn trigger_explain_names_the_first_failed_step_and_what_to_do() {
    let (fixture, tools) = authenticated_setup("explain", &["automation"]).await;
    fixture
        .add_collection("type ExplainInput { message: String }")
        .await;
    let edit = |kind: &str, id: &str, set: Value| json!({"argv":["automation","edit",kind],"target_id":id,"set":set});
    ok(
        &tools,
        edit(
            "event-source",
            "input",
            json!({"source_collection":"ExplainInput","filter":"{message: {_eq: \"go\"}}"}),
        ),
    )
    .await;
    ok(
        &tools,
        edit(
            "task",
            "work",
            json!({"prompt_template":"Do {{ doc.message }}"}),
        ),
    )
    .await;
    ok(&tools, edit("trigger", "on-input", json!({"task_id":"work","source":{"kind":"event","event_source_id":"input"},"session_id_template":"game:{{ doc.message }}","create_session":true,"max_fires_per_hour":50}))).await;

    let healthy = ok(&tools, json!({"argv":["trigger","explain","on-input"]})).await;
    assert!(
        healthy["answer"].as_str().unwrap().contains("healthy"),
        "{healthy}"
    );
    assert_eq!(healthy["metadata"]["create_session"], true);
    assert_eq!(healthy["metadata"]["max_fires_per_hour"], 50);
    let raw = config_call(&tools, &["trigger", "explain", "on-input"])
        .await
        .unwrap();
    let position = |key: &str| raw.find(&format!("\"{key}\"")).unwrap();
    assert!(position("answer") < position("how_to_proceed"), "{raw}");
    assert!(position("how_to_proceed") < position("metadata"), "{raw}");

    let response = fixture
        .agent_access()
        .write(
            "test.explain_doc",
            r#"mutation { create_ExplainInput(input: {message: "stop"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let doc = gents_store::graphql::created_doc_id(&response, "ExplainInput").unwrap();
    let filtered = ok(
        &tools,
        json!({"argv":["trigger","explain"],"target_id":"on-input","options":{"source-doc":doc}}),
    )
    .await;
    assert!(
        filtered["answer"].as_str().unwrap().starts_with("filter:"),
        "{filtered}"
    );

    let missing = ok(
        &tools,
        json!({"argv":["trigger","explain","on-input"],"options":{"source-doc":"no-such-doc"}}),
    )
    .await;
    assert!(
        missing["answer"]
            .as_str()
            .unwrap()
            .starts_with("source_document:"),
        "{missing}"
    );

    ok(
        &tools,
        edit("trigger", "on-input", json!({"enabled":false})),
    )
    .await;
    let disabled = ok(&tools, json!({"argv":["trigger","explain","on-input"]})).await;
    assert!(
        disabled["answer"]
            .as_str()
            .unwrap()
            .starts_with("trigger: disabled"),
        "{disabled}"
    );
    assert!(
        disabled["how_to_proceed"]
            .as_str()
            .unwrap()
            .contains("enabled: true"),
        "{disabled}"
    );
}

#[nuclei::test]
async fn ux_preview_explains_itself_and_names_a_missing_plugin() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = ux_preview_tools("ux-preview", home.path()).await;
    let help = ok(&tools, json!({"argv":["ux","preview","--help"]})).await;
    assert!(help.as_str().unwrap().starts_with("ux preview: "), "{help}");
    let missing = refused(&tools, json!({"argv":["ux","preview","nope"]})).await;
    assert!(missing.contains("no page"), "{missing}");
    let unknown = refused(
        &tools,
        json!({"argv":["ux","preview","nope"],"options":{"theme":"dark"}}),
    )
    .await;
    assert!(unknown.contains("options.viewport only"), "{unknown}");
    // A host file outside the agent's tool root is not read as a draft: this
    // agent has no file tools and no root.
    let outside = tempfile::tempdir().unwrap();
    let draft = outside.path().join("page.js");
    std::fs::write(&draft, "export default {}").unwrap();
    let host_file = refused(
        &tools,
        json!({"argv":["ux","preview",draft.to_string_lossy()]}),
    )
    .await;
    assert!(
        host_file.contains("not a page file this agent may read")
            && host_file.contains("effective tool root"),
        "{host_file}"
    );
}

#[nuclei::test]
#[ignore = "needs a system browser and a built preview page beside the test binary"]
async fn ux_preview_reports_text_first_through_the_config_tool() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = ux_preview_tools("ux-preview-live", home.path()).await;
    ok(
        &tools,
        json!({
            "argv": ["page", "create"],
            "set": {
                "page_id": "probe",
                "display_name": "Probe",
                "module": "import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk'\n\
                    import { jsx } from 'react/jsx-runtime'\n\
                    export default { id: 'probe', register(ctx) { ctx.register({ id: 'page', area: PLUGIN_PAGE_AREA, \
                    render: () => jsx('h1', { children: 'hello from the probe' }) }) } }\n",
            }
        }),
    )
    .await;
    let report = ok(&tools, json!({"argv":["ux","preview","page/probe"]})).await;
    let report = report.as_str().unwrap();
    assert!(
        report.starts_with("page/probe at 1280x800: rendered 2 of 2 themes"),
        "{report}"
    );
    let visible = report.find("hello from the probe").expect(report);
    let next = report.find("\nNext: ").expect(report);
    let metadata = report.find("\nMetadata:").expect(report);
    assert!(visible < next && next < metadata, "{report}");
    assert!(home
        .path()
        .join("ux-preview/page_probe/light.png")
        .is_file());
    assert!(home
        .path()
        .join("ux-preview/page_probe/report.json")
        .is_file());
}

#[nuclei::test]
async fn help_pages_stay_within_their_size_ceilings() {
    let (_fixture, tools) = skilled_setup(
        "help-sizes",
        &["node", "agent", "tools", "profile", "automation"],
    )
    .await;
    let mut rows = Vec::new();
    for (argv, ceiling) in [
        (json!(["help"]), HELP_INDEX_CEILING),
        (json!(["help", "tools"]), 2_450),
        (json!(["tools", "update", "--help"]), 1_450),
        (json!(["tools", "update", "--help", "host"]), 2_200),
        (json!(["tools", "update", "--help", "datastore"]), 850),
        (json!(["tools", "update", "--help", "integrations"]), 1_400),
        (json!(["help", "datastore"]), 2_600),
        (json!(["datastore", "create", "--help"]), 2_450),
        (json!(["help", "automation"]), 2_600),
        (json!(["help", "task"]), 1_100),
        (json!(["task", "create", "--help"]), 1_550),
        (json!(["help", "trigger"]), 1_250),
        (json!(["trigger", "create", "--help"]), 1_350),
        (json!(["help", "event-source"]), 650),
        (json!(["event-source", "create", "--help"]), 900),
        (json!(["help", "agent"]), 2_450),
    ] {
        let page = text(&tools, json!({"argv":argv})).await;
        rows.push((argv.to_string(), page.len(), ceiling));
    }
    assert_sizes(&rows);

    let groups = text(&tools, json!({"argv":["tools","update","--help"]})).await;
    assert!(
        groups.contains(r#"["tools","update","--help",FIELD]"#),
        "{groups}"
    );
    assert!(groups.contains("A group in set replaces that whole group"));
    assert!(groups.contains("next top-level tool call"), "{groups}");
    assert!(
        !groups.contains("clamped to"),
        "the group list carries no shapes: {groups}"
    );
    let host = text(&tools, json!({"argv":["tools","update","--help","host"]})).await;
    assert!(
        host.contains("Tools.host: ") && host.contains("allowed_argv_prefixes"),
        "{host}"
    );
    assert!(
        !host.contains("self_config_categories"),
        "one group, not every group: {host}"
    );
    assert_eq!(
        text(&tools, json!({"argv":["help","tools","host"]})).await,
        host
    );
    let verb = text(&tools, json!({"argv":["task","create","--help"]})).await;
    let page = text(&tools, json!({"argv":["help","task"]})).await;
    assert!(verb.contains("prompt_template") && !page.contains("rendered per invocation"));
    assert!(
        !verb.contains("skip_exit_codes") && page.contains("skip_exit_codes"),
        "notes live on the resource page only: {verb}"
    );
}

#[nuclei::test]
async fn receipts_stay_within_their_size_ceilings() {
    let (_fixture, tools) =
        authenticated_setup("receipt-sizes", &["node", "tools", "automation"]).await;
    let entries = json!([
        {"kind":"query","tool_name":"get_game","collection":"IsleGame","description":"The current game document.","fields":["game_id","seed","max_rounds","status","winner","created_at"]},
        {"kind":"query","tool_name":"latest_snapshot","collection":"IsleSnapshot","description":"The latest state snapshot.","fields":["game_id","round","actor","status","state","created_at"]},
        {"kind":"query","tool_name":"recent_events","collection":"IsleEvent","description":"Game events, newest first.","fields":["game_id","seq","kind","actor","isle","target","ships","round","detail"]},
    ]);
    let created = text(
        &tools,
        json!({"argv":["datastore","create","isles"],"set":{"display_name":"Isles","entries":entries}}),
    )
    .await;
    let receipt: Value = serde_json::from_str(&created).unwrap();
    assert_eq!(receipt["committed"], true, "{created}");
    let echoed = receipt["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["field"] == "entries")
        .unwrap_or_else(|| panic!("{created}"));
    assert!(
        echoed["to"]["chars"].is_u64() && echoed["to"]["sha256"].is_string(),
        "a long value the caller sent is summarized: {created}"
    );
    assert!(created.contains("next top-level tool call"), "{created}");
    let read = text(&tools, json!({"argv":["datastore","get","isles"]})).await;
    assert!(
        read.contains("latest_snapshot"),
        "the saved value is one read away: {read}"
    );
    let mut smaller = entries.clone();
    smaller.as_array_mut().unwrap().pop();
    let updated = text(
        &tools,
        json!({"argv":["datastore","update","isles"],"set":{"entries":smaller}}),
    )
    .await;
    assert!(
        updated.contains("recent_events"),
        "the replaced value stays readable in the receipt: {updated}"
    );
    let tools_update = text(
        &tools,
        json!({"argv":["tools","update"],"set":{"display_name":"Isle tools"}}),
    )
    .await;
    assert!(
        tools_update.contains("next top-level tool call"),
        "{tools_update}"
    );
    let validate = text(&tools, json!({"argv":["validate"]})).await;
    assert_sizes(&[
        (
            "datastore create, three entries".into(),
            created.len(),
            1_050,
        ),
        (
            "datastore update, replacing entries".into(),
            updated.len(),
            1_400,
        ),
        ("tools update, one field".into(), tools_update.len(), 700),
        ("validate".into(), validate.len(), 700),
    ]);
}

#[nuclei::test]
async fn agent_create_without_preset_binds_empty_tools_and_supports_tools_update() {
    let (fixture, tools) =
        authenticated_setup("agent-create-empty-tools", &["node", "tools", "profile"]).await;
    fixture.grant_node_administration().await;
    let profile = format!("{}:inference", fixture.agent_did());
    let created = ok(
        &tools,
        json!({
            "argv": ["agent", "create"],
            "options": {
                "display-name": "Database Worker",
                "system-prompt": "Process records.",
                "profile": profile
            }
        }),
    )
    .await;
    let agent_did = created["agent_did"].as_str().unwrap().to_owned();
    let expected_tools_id = format!("{agent_did}:tools");

    let context = ok(
        &tools,
        json!({"argv": ["context", "get"], "options": {"agent": agent_did}}),
    )
    .await;
    assert_eq!(
        context["document"]["tools_id"], expected_tools_id,
        "{context}"
    );

    let tools_doc = ok(
        &tools,
        json!({"argv": ["tools", "get"], "options": {"agent": agent_did}}),
    )
    .await;
    assert_eq!(
        tools_doc["document"]["tools_id"], expected_tools_id,
        "{tools_doc}"
    );

    let updated = ok(
        &tools,
        json!({
            "argv": ["tools", "update"],
            "options": {"agent": agent_did},
            "set": {"datastore": {"enable_defra_query": true}}
        }),
    )
    .await;
    assert_eq!(updated["committed"], true, "{updated}");
    assert_eq!(updated["target_id"], expected_tools_id, "{updated}");
}

#[nuclei::test]
async fn missing_tools_id_and_missing_root_and_unpublished_profile_return_actionable_recovery() {
    let parse_refused = |raw: &str| -> Value {
        serde_json::from_str(raw.strip_prefix("tool call error: ").unwrap_or(raw))
            .unwrap_or_else(|error| panic!("{error}: {raw}"))
    };
    let (fixture, tools) =
        authenticated_setup("actionable-recovery", &["node", "tools", "profile"]).await;
    fixture.grant_node_administration().await;
    let _root = fixture.admitted_workspace_root().await;
    let profile = format!("{}:inference", fixture.agent_did());

    let preset_without_root = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["agent", "create"],
                "options": {
                    "display-name": "Hostless",
                    "system-prompt": "Work.",
                    "preset": "readonly",
                    "profile": profile
                }
            }),
        )
        .await,
    );
    let root_error = preset_without_root["error"].as_str().unwrap();
    assert!(
        root_error.contains("active host tools require an explicit root")
            && root_error.contains("omit --preset")
            && root_error.contains("pass --root"),
        "{preset_without_root}"
    );

    let bad_profile = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["agent", "create"],
                "options": {
                    "display-name": "NoProfile",
                    "system-prompt": "Work.",
                    "profile": "missing-profile"
                }
            }),
        )
        .await,
    );
    assert_eq!(
        bad_profile["recovery"]["next_call"],
        json!({"argv": ["profile", "list"]}),
        "{bad_profile}"
    );
    assert!(
        bad_profile["error"]
            .as_str()
            .unwrap()
            .contains("options.profile"),
        "{bad_profile}"
    );

    ok(
        &tools,
        json!({
            "argv": ["context", "create"],
            "target_id": "bare-ctx",
            "set": {"system_prompt": "Work."}
        }),
    )
    .await;
    let created = ok(
        &tools,
        json!({
            "argv": ["agent", "create"],
            "options": {
                "display-name": "Detached",
                "context-id": "bare-ctx",
                "profile": profile
            }
        }),
    )
    .await;
    let agent_did = created["agent_did"].as_str().unwrap().to_owned();
    let missing_tools = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["tools", "update"],
                "options": {"agent": agent_did},
                "set": {"display_name": "Recreated"}
            }),
        )
        .await,
    );
    let missing_error = missing_tools["error"].as_str().unwrap();
    let expected_tools_id = format!("{agent_did}:tools");
    assert!(
        missing_error.contains("bound tools_id is missing")
            && missing_error.contains("tools")
            && missing_error.contains("create")
            && missing_error.contains("context")
            && missing_error.contains("update")
            && missing_error.contains(&agent_did),
        "{missing_tools}"
    );
    assert_eq!(
        missing_tools["recovery"]["next_call"],
        json!({"argv": ["tools", "create"], "target_id": expected_tools_id}),
        "{missing_tools}"
    );
    ok(&tools, missing_tools["recovery"]["next_call"].clone()).await;
    ok(
        &tools,
        json!({
            "argv": ["context", "update"],
            "options": {"agent": agent_did},
            "set": {"tools_id": expected_tools_id}
        }),
    )
    .await;
    ok(
        &tools,
        json!({
            "argv": ["tools", "update"],
            "options": {"agent": agent_did},
            "set": {"display_name": "Recreated"}
        }),
    )
    .await;
}

#[nuclei::test]
async fn self_config_top_friction_v2_recoveries_replay_cleanly() {
    let parse_refused = |raw: &str| -> Value {
        serde_json::from_str(raw.strip_prefix("tool call error: ").unwrap_or(raw))
            .unwrap_or_else(|error| panic!("{error}: {raw}"))
    };
    let (fixture, tools) =
        authenticated_setup("top-friction-v2", &["node", "tools", "profile"]).await;
    fixture.grant_node_administration().await;
    let admitted_root = fixture.admitted_workspace_root().await;
    let profile = format!("{}:inference", fixture.agent_did());

    let missing_root = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["tools", "update"],
                "set": {"host": {"files": {"mode": "ReadOnly"}}}
            }),
        )
        .await,
    );
    let root_msg = missing_root["error"].as_str().unwrap();
    assert!(
        root_msg.contains("set.host.root") && root_msg.contains(&admitted_root),
        "{missing_root}"
    );
    assert_eq!(
        missing_root["recovery"]["next_call"],
        json!({"argv": ["tools", "get"]}),
        "{missing_root}"
    );
    ok(&tools, missing_root["recovery"]["next_call"].clone()).await;

    let set_profile = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["agent", "create"],
                "set": {"profile": profile},
                "options": {"display-name": "MovedProfile", "system-prompt": "Work."}
            }),
        )
        .await,
    );
    let created = ok(&tools, set_profile["recovery"]["next_call"].clone()).await;
    let helper_did = created["agent_did"].as_str().unwrap().to_owned();
    let expected_tools_id = format!("{helper_did}:tools");
    let expected_context_id = format!("{helper_did}:context");

    let missing_profile_set = parse_refused(
        &refused(
            &tools,
            json!({
                "argv": ["agent", "create"],
                "set": {"display_name": "MissingProfile", "system_prompt": "Work."}
            }),
        )
        .await,
    );
    assert_eq!(
        missing_profile_set["recovery"]["next_call"],
        json!({"argv": ["profile", "list"]}),
        "{missing_profile_set}"
    );
    ok(&tools, missing_profile_set["recovery"]["next_call"].clone()).await;

    for (label, call, expected_id) in [
        (
            "tools get",
            json!({"argv": ["tools", "get"], "target_id": helper_did}),
            &expected_tools_id,
        ),
        (
            "tools preview update",
            json!({"argv": ["tools", "preview", "update"], "target_id": helper_did, "set": {"display_name": "Helper Tools"}}),
            &expected_tools_id,
        ),
        (
            "tools update",
            json!({"argv": ["tools", "update"], "target_id": helper_did, "set": {"display_name": "Helper Tools"}}),
            &expected_tools_id,
        ),
        (
            "context get",
            json!({"argv": ["context", "get"], "target_id": helper_did}),
            &expected_context_id,
        ),
        (
            "context preview update",
            json!({"argv": ["context", "preview", "update"], "target_id": helper_did, "set": {"display_name": "Helper Context"}}),
            &expected_context_id,
        ),
        (
            "context update",
            json!({"argv": ["context", "update"], "target_id": helper_did, "set": {"display_name": "Helper Context"}}),
            &expected_context_id,
        ),
    ] {
        let bare_err = parse_refused(&refused(&tools, call).await);
        let bare_msg = bare_err["error"].as_str().unwrap();
        assert!(
            bare_msg.contains(expected_id.as_str()),
            "{label}: {bare_err}"
        );
        assert_eq!(
            bare_err["recovery"]["next_call"]["target_id"],
            json!(expected_id),
            "{label}: {bare_err}"
        );
        let replayed = ok(&tools, bare_err["recovery"]["next_call"].clone()).await;
        assert!(
            replayed.get("document").is_some() || replayed["target_id"] == json!(expected_id),
            "{label} replay: {replayed}"
        );
    }
}

const HELP_INDEX_CEILING: usize = 1_900;

#[nuclei::test]
async fn source_page_plugin_ux_help_and_receipts_stay_within_ceilings() {
    let fixture =
        gents_automation::test_support::self_config_fixture("source-ux-help-ceilings").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    let mut cfg = config(&["tools"]);
    cfg.agent_did = fixture.agent_did().to_owned();
    cfg.preview = true;
    cfg.enable_pack_install = true;
    cfg.enable_pack_authority = false;
    cfg.enable_schema_tool = true;
    cfg.process_ceiling.file_mode = gents_documents::FileToolMode::ReadOnly;
    let tools = fixture.tools_with_config(&cfg);

    let mut rows = Vec::new();
    for (argv, ceiling) in [
        (json!(["help", "source"]), 2_600),
        (json!(["help", "source", "plugin"]), 2_600),
        (json!(["help", "source", "lens"]), 2_600),
        (json!(["help", "source", "page"]), 2_600),
        (json!(["help", "source", "view"]), 2_600),
        (json!(["help", "page"]), 2_200),
        (json!(["help", "plugin"]), 2_600),
        (json!(["help", "ux"]), 2_600),
        (json!(["help", "ux", "lint"]), 2_600),
    ] {
        let out = text(&tools, json!({"argv": argv})).await;
        rows.push((argv.to_string(), out.len(), ceiling));
    }
    assert_sizes(&rows);

    let page_help = text(&tools, json!({"argv": ["help", "page"]})).await;
    assert!(
        !page_help.contains("no JSX or TypeScript") && page_help.contains("oxc"),
        "{page_help}"
    );
    let source_plugin = text(&tools, json!({"argv": ["help", "source", "plugin"]})).await;
    assert!(
        source_plugin.contains("no enable_pack_authority needed")
            && source_plugin.contains("native plugins"),
        "{source_plugin}"
    );
    let ux_help = text(&tools, json!({"argv": ["help", "ux"]})).await;
    assert!(
        ux_help.starts_with("ux:") && ux_help.contains("ux lint FILE"),
        "{ux_help}"
    );

    // Compact source receipts stay within byte ceilings.
    let created = text(
        &tools,
        json!({
            "argv": ["source", "create", "tiny_plug"],
            "set": {
                "kind": "plugin",
                "spec": {"language": "js"},
                "files": {"src/main.js": "module.exports = () => ({ ok: true });"}
            }
        }),
    )
    .await;
    let shown = text(&tools, json!({"argv": ["source", "get", "tiny_plug"]})).await;
    let listed = text(&tools, json!({"argv": ["source", "list"]})).await;
    let del_preview = text(
        &tools,
        json!({"argv": ["source", "preview", "delete", "tiny_plug"]}),
    )
    .await;
    let del_preview_json: Value = serde_json::from_str(&del_preview).unwrap();
    let deleted = text(&tools, del_preview_json["apply_with"].clone()).await;
    assert_sizes(&[
        ("source create receipt".into(), created.len(), 700),
        ("source get receipt".into(), shown.len(), 900),
        ("source list receipt".into(), listed.len(), 700),
        (
            "source preview delete receipt".into(),
            del_preview.len(),
            700,
        ),
        ("source delete receipt".into(), deleted.len(), 700),
    ]);

    // page lint is admitted with pack_install alone (without tools category),
    // and help ux works even when config preview is false.
    ok(
        &tools,
        json!({
            "argv": ["page", "create", "sample_page"],
            "set": {
                "display_name": "Sample",
                "module": "export default { id: 'sample_page', name: 'Sample', register(ctx) { ctx.registerMany([]); } };"
            }
        }),
    )
    .await;
    let mut pack_only = config(&[]);
    pack_only.agent_did = fixture.agent_did().to_owned();
    pack_only.preview = false;
    pack_only.enable_pack_install = true;
    pack_only.process_ceiling.file_mode = gents_documents::FileToolMode::ReadOnly;
    let pack_only_tools = fixture.tools_with_config(&pack_only);
    let linted = ok(
        &pack_only_tools,
        json!({"argv": ["page", "lint", "sample_page"]}),
    )
    .await;
    assert_eq!(linted["admitted"], true, "{linted}");
    let ux_help_no_preview = text(&pack_only_tools, json!({"argv": ["help", "ux"]})).await;
    assert!(
        ux_help_no_preview.starts_with("ux:") && ux_help_no_preview.contains("page lint ID"),
        "{ux_help_no_preview}"
    );

    // help ux lint works even when file_mode is Off (directing to page lint ID),
    // and source preview delete requires preview grant.
    let mut no_files = config(&["tools"]);
    no_files.agent_did = fixture.agent_did().to_owned();
    no_files.preview = false;
    no_files.process_ceiling.file_mode = gents_documents::FileToolMode::Off;
    let no_files_tools = fixture.tools_with_config(&no_files);
    let ux_lint_no_files = text(&no_files_tools, json!({"argv": ["help", "ux", "lint"]})).await;
    assert!(
        ux_lint_no_files.contains("page lint ID")
            && ux_lint_no_files.contains("requires file access"),
        "{ux_lint_no_files}"
    );
    let preview_refused = refused(
        &no_files_tools,
        json!({"argv": ["source", "preview", "delete", "anything"]}),
    )
    .await;
    assert!(
        preview_refused.contains("source preview delete is not granted"),
        "{preview_refused}"
    );
}
