use super::*;
use serde_json::json;

#[test]
fn minimal_tools_round_trip_without_disabled_group_boilerplate() {
    let authored = json!({
        "tools_id": "coding", "node_did": "did:key:example",
        "host": {"root": ".", "files": {"mode": "ReadWrite"}}
    });
    let tools: Tools = serde_json::from_value(authored.clone()).unwrap();
    assert!(tools.remote.is_none());
    assert!(tools.host.as_ref().unwrap().bash.is_none());
    assert_eq!(serde_json::to_value(&tools).unwrap(), authored);
    assert_eq!(
        serde_json::from_value::<Tools>(serde_json::to_value(&tools).unwrap()).unwrap(),
        tools
    );
}

#[test]
fn missing_and_null_remote_defaults_grant_no_tools() {
    let tools: Tools = serde_json::from_value(json!({
        "tools_id": "research", "node_did": "did:key:example",
        "remote": {"services": [{"mcp_service_id": "web", "tool_names": null, "style": null}]}
    }))
    .unwrap();
    let service = &tools.remote.as_ref().unwrap().services[0];
    assert!(service.tool_names.is_empty());
    assert!(service.background_tool_names.is_empty());
    assert!(!service.required);
    assert_eq!(service.style, RemoteToolStyle::Discovery);
    assert_eq!(
        serde_json::to_value(tools).unwrap(),
        json!({
            "tools_id": "research", "node_did": "did:key:example",
            "remote": {"services": [{"mcp_service_id": "web"}]}
        })
    );
}

fn document(groups: serde_json::Value) -> Tools {
    let mut value = groups;
    value["tools_id"] = "tools".into();
    value["node_did"] = "owner".into();
    serde_json::from_value(value).unwrap()
}

#[test]
fn integrations_plugins_job_block_errors_name_the_field() {
    let tools = |job: serde_json::Value| {
        document(
            json!({"agents":{"target_ids":["a"]},"integrations":{"plugins":[{"plugin":"ns/runner","job":job}]}}),
        )
    };
    assert!(tools(json!({"agent_targets":["a"]})).validate().is_ok());
    for (job, field) in [
        (json!({"agent_targets":[]}), "job.agent_targets"),
        (json!({"agent_targets":["a"],"max_live":0}), "job.max_live"),
        (
            json!({"agent_targets":["a"],"policy":{"trusted_packs":["not a pack"]}}),
            "job.policy.trusted_packs",
        ),
        (
            json!({"agent_targets":["a"],"policy":{"trusted_packs":["Bad-Pack"]}}),
            "job.policy.trusted_packs",
        ),
        (
            json!({"agent_targets":["a"],"policy":{"trusted_packs":["ns/pack@1.0.0"]}}),
            "job.policy.trusted_packs",
        ),
    ] {
        let message = tools(job).validate().unwrap_err().to_string();
        assert!(
            message.contains(&format!("integrations.plugins[ns/runner].{field}")),
            "{message}"
        );
    }
}

#[test]
fn unknown_job_policy_keys_are_rejected() {
    let doc = json!({
        "tools_id": "coding",
        "node_did": "did:key:example",
        "agents": {"target_ids": ["a"]},
        "integrations": {"plugins": [{"plugin": "ns/runner", "job": {
            "agent_targets": ["a"],
            "policy": {"trusted_packs": ["ns/pack"], "project_roots": ["/work"]},
        }}]}
    });
    assert!(serde_json::from_value::<Tools>(doc).is_err());
}

#[test]
fn unknown_integration_keys_fail_deserialization() {
    for unknown in [
        json!({"eth_tool_ids": ["eth-mainnet"], "plugins": []}),
        json!({"not_a_group": true}),
    ] {
        let doc = json!({
            "tools_id": "coding", "node_did": "did:key:example",
            "integrations": unknown
        });
        assert!(serde_json::from_value::<Tools>(doc).is_err());
    }
}

fn hiding(hidden: &[&str], script: bool) -> Tools {
    let mut tools = document(if script {
        json!({"integrations": {"plugins": [{"plugin": "gents/script", "tool_calls": true}]}})
    } else {
        json!({})
    });
    tools.hidden_tool_names = hidden.iter().map(|name| name.to_string()).collect();
    tools
}

#[test]
fn hiding_configuration_conforms_to_lean() {
    gents_lean_vocab::families::tool_presentation_configuration_valid::replay(|case| {
        let mut hidden = Vec::new();
        if case.hides_others {
            hidden.push("db");
        }
        if case.hides_gateway {
            hidden.push("agent");
        }
        hiding(&hidden, case.script_selected)
            .validation_violations()
            .is_empty()
    });
}

fn wired(tool: &str, selected: bool, script: bool) -> Tools {
    let mut plugins = Vec::new();
    if selected {
        plugins.push(json!({"plugin": format!("gents/{tool}")}));
    }
    if script {
        plugins.push(json!({"plugin": "gents/script", "tool_calls": true}));
    }
    document(json!({"integrations": {"plugins": plugins}}))
}

#[test]
fn wiring_lists_hidden_tools_as_lean_says() {
    gents_lean_vocab::families::tool_presentation_listed_after_wiring::replay(|case| {
        if case.default_hidden {
            let tool = "charts";
            let before = wired(tool, case.selected_before, case.script_before);
            let mut after = wired(tool, case.selected_after, case.script_after);
            if case.listed {
                after.hidden_tool_names = vec![tool.to_owned()];
            }
            after.list_hidden_after_wiring(&before);
            after.hidden_tool_names.iter().any(|name| name == tool)
        } else {
            let tool = "custom_surface_tool";
            let before = wired("unused", false, case.script_before);
            let mut after = wired("unused", false, case.script_after);
            if case.listed {
                after.hidden_tool_names = vec![tool.to_owned()];
            }
            let before_surface = if case.selected_before {
                vec![tool.to_owned()]
            } else {
                Vec::new()
            };
            let after_surface = if case.selected_after {
                vec![tool.to_owned()]
            } else {
                Vec::new()
            };
            after.list_hidden_after_wiring_with_surface_tools(
                &before,
                &before_surface,
                &after_surface,
            );
            after.hidden_tool_names.iter().any(|name| name == tool)
        }
    });
}

#[test]
fn wiring_any_non_gateway_pack_plugin_hides_it_under_script_and_keeps_operator_choice() {
    let before = document(json!({
        "integrations": {"plugins": [{"plugin": "gents/script", "tool_calls": true}]}
    }));
    let mut after = document(json!({
        "integrations": {"plugins": [
            {"plugin": "gents/script", "tool_calls": true},
            {"plugin": "gents/darwin", "tool_calls": true},
            {"plugin": "acme/custom_pack"}
        ]}
    }));
    after.list_hidden_after_wiring(&before);
    assert!(after.hidden_tool_names.iter().any(|name| name == "darwin"));
    assert!(after
        .hidden_tool_names
        .iter()
        .any(|name| name == "custom_pack"));
    assert!(!after.hidden_tool_names.iter().any(|name| name == "script"));

    let mut operator_hoisted = after.clone();
    operator_hoisted
        .hidden_tool_names
        .retain(|name| name != "darwin");
    let mut after_rewire = operator_hoisted.clone();
    after_rewire.list_hidden_after_wiring(&operator_hoisted);
    assert!(!after_rewire
        .hidden_tool_names
        .iter()
        .any(|name| name == "darwin"));
    assert!(after_rewire
        .hidden_tool_names
        .iter()
        .any(|name| name == "custom_pack"));
}

#[test]
fn wiring_script_hides_default_hidden_builtins_and_web_crawl_and_keeps_operator_choice() {
    let before = document(json!({
        "built_ins": {"enable_p2p_tool": true},
        "self_config": {"enable_self_config": true},
        "integrations": {"plugins": [{"plugin": "gents/web_crawl"}]}
    }));
    let mut after = document(json!({
        "built_ins": {"enable_p2p_tool": true},
        "self_config": {"enable_self_config": true},
        "integrations": {"plugins": [
            {"plugin": "gents/web_crawl"},
            {"plugin": "gents/script", "tool_calls": true}
        ]}
    }));
    let surface_tools = vec!["mailbox".to_owned()];
    after.list_hidden_after_wiring_with_surface_tools(&before, &surface_tools, &surface_tools);
    assert_eq!(
        after.hidden_tool_names,
        vec!["web_crawl", "config", "db", "sessions", "memory", "mailbox"]
    );

    let mut operator_showed_db_and_config = after.clone();
    operator_showed_db_and_config
        .hidden_tool_names
        .retain(|name| name != "db" && name != "config" && name != "mailbox");
    let mut after_rewire = operator_showed_db_and_config.clone();
    after_rewire.list_hidden_after_wiring_with_surface_tools(
        &operator_showed_db_and_config,
        &surface_tools,
        &surface_tools,
    );
    assert_eq!(
        after_rewire.hidden_tool_names,
        vec!["web_crawl", "sessions", "memory"]
    );
}

#[test]
fn non_plugin_default_hidden_tools_cover_db_and_memory_and_conform_to_default_hidden() {
    for name in Tools::NON_PLUGIN_DEFAULT_HIDDEN_TOOLS {
        assert!(
            gents_loop::tool_policy::presentation::default_hidden(name),
            "{name} in NON_PLUGIN_DEFAULT_HIDDEN_TOOLS must satisfy default_hidden"
        );
    }
    let before = document(json!({
        "host": {"files": {"mode": "ReadOnly"}},
        "built_ins": {"enable_memory_tool": true, "enable_session_history_tool": false},
        "datastore": {"write_collections": ["Notes"]}
    }));
    let mut after = document(json!({
        "host": {"files": {"mode": "ReadOnly"}},
        "built_ins": {"enable_memory_tool": true, "enable_session_history_tool": false},
        "datastore": {"write_collections": ["Notes"]},
        "integrations": {"plugins": [{"plugin": "gents/script", "tool_calls": true}]}
    }));
    after.list_hidden_after_wiring(&before);
    assert_eq!(
        after.hidden_tool_names,
        vec!["grep", "glob", "db", "memory"]
    );
    assert!(!after
        .hidden_tool_names
        .iter()
        .any(|name| name == "list_files"));

    let before_empty = document(json!({
        "built_ins": {"enable_memory_tool": false, "enable_session_history_tool": false},
        "datastore": {"write_collections": []}
    }));
    let mut after_empty = document(json!({
        "built_ins": {"enable_memory_tool": false, "enable_session_history_tool": false},
        "datastore": {"write_collections": []},
        "integrations": {"plugins": [{"plugin": "gents/script", "tool_calls": true}]}
    }));
    after_empty.list_hidden_after_wiring(&before_empty);
    assert!(
        after_empty.hidden_tool_names.is_empty(),
        "{:?}",
        after_empty.hidden_tool_names
    );
}

#[test]
fn hidden_names_are_exact_and_round_trip_but_bind_only_writes() {
    let tools = hiding(&["db"], true);
    let value = serde_json::to_value(&tools).unwrap();
    assert_eq!(value["hidden_tool_names"], json!(["db"]));
    assert_eq!(serde_json::from_value::<Tools>(value).unwrap(), tools);
    let mut absent = serde_json::to_value(hiding(&[], true)).unwrap();
    assert!(absent.get("hidden_tool_names").is_none());
    absent["hidden_tool_names"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<Tools>(absent)
        .unwrap()
        .hidden_tool_names
        .is_empty());
    for bad in [" db", "db*", ""] {
        let violations = hiding(&[bad], true).stored_violations();
        assert!(
            violations
                .iter()
                .any(|v| v.starts_with("hidden_tool_names")),
            "{bad:?}: {violations:?}"
        );
    }
    let unreachable = hiding(&["db"], false);
    assert!(unreachable.validate_stored().is_ok());
    let refusal = unreachable.validate().unwrap_err().to_string();
    assert!(
        refusal.contains("select script with tool_calls: true"),
        "{refusal}"
    );
}

#[test]
fn a_job_target_the_caller_cannot_start_is_refused_on_write_only() {
    let tools = |agents: serde_json::Value| {
        let mut value = json!({"integrations": {"plugins": [
            {"plugin": "ns/runner", "job": {"agent_targets": ["a", "b"]}}
        ]}});
        if !agents.is_null() {
            value["agents"] = agents;
        }
        document(value)
    };
    let refused = tools(json!({"target_ids": ["a"]}));
    let message = refused.validate().unwrap_err().to_string();
    assert!(
        message.contains("integrations.plugins[ns/runner].job.agent_targets names [\"b\"]"),
        "{message}"
    );
    assert!(refused.validate_stored().is_ok());
    assert!(tools(serde_json::Value::Null).validate().is_err());
    assert!(tools(json!({"target_ids": ["a", "b"]})).validate().is_ok());
    assert!(tools(json!({"target_ids": ["a", "b"], "enabled": false}))
        .validate()
        .is_ok());
}
