use crate::support::*;

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn agent_create_clone_disable_round_trip_and_enriched_show() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    std::fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-agent-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-agent-{}", Uuid::new_v4().simple());

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let profile_id = init
        .get("inference_profile_id")
        .and_then(Value::as_str)
        .context("init output missing inference_profile_id")?
        .to_string();
    // Host-tool presets run only under the WorkspaceRoot init published.
    let tool_root = init
        .get("tool_root")
        .and_then(Value::as_str)
        .context("init output missing tool_root")?
        .to_string();

    let (serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    serve
        .capturing(async {
            wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    let created = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "create",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--display-name",
            "Research Assistant",
            "--system-prompt",
            "Use the config tool to configure yourself and write a concise report.",
            "--preset",
            "write",
            "--root",
            &tool_root,
            "--profile-id",
            &profile_id,
        ],
    )?;
    assert_eq!(
        created.get("committed").and_then(Value::as_bool),
        Some(true)
    );
    let agent_did = created
        .get("agent_did")
        .and_then(Value::as_str)
        .context("create output missing agent_did")?
        .to_string();
    assert!(
        agent_did.starts_with("did:key:") && agent_did != node_did,
        "agent create mints the Agent its own DID: {agent_did}"
    );

    let source_show = run_cli_json(
        &home_dir,
        &["config", "agent", "show", &agent_did, "--graphql", &graphql],
    )?;
    assert_eq!(source_show["resolved"]["preset_name"], "write");
    let execution_id = source_show
        .pointer("/resolved/profile/execution_id")
        .and_then(Value::as_str)
        .context("init profile missing execution_id")?;
    assert_eq!(
        source_show
            .pointer("/resolved/execution/execution_id")
            .and_then(Value::as_str),
        Some(execution_id),
        "agent show must name the execution bound to its selected profile"
    );
    assert_eq!(
        source_show
            .pointer("/resolved/execution/display_name")
            .and_then(Value::as_str),
        Some("Default")
    );
    let mut source_tools = source_show["resolved"]["tools"].clone();
    source_tools["self_config"] = serde_json::json!({"enable_self_config": true, "self_config_categories": ["agent", "tools", "profile"], "self_config_preview": true});
    let tools_file = home_dir.join("source-self-config.json");
    write_json_file(&tools_file, &source_tools)?;
    run_cli_json(
        &home_dir,
        &[
            "config",
            "tools",
            "set",
            "--graphql",
            &graphql,
            "--file",
            tools_file.to_str().unwrap(),
        ],
    )?;

    let override_root = std::path::Path::new(&tool_root).join("b4-clone-subdir");
    std::fs::create_dir_all(&override_root)?;
    let node_home =
        crate::support::graphql::served_home(&graphql).context("missing served home")?;
    let cloned = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "clone",
            &agent_did,
            "--graphql",
            &graphql,
            "--home",
            node_home.to_str().unwrap(),
            "--display-name",
            "Cloned Assistant",
            "--root",
            override_root.to_str().unwrap(),
            "--profile-id",
            &profile_id,
        ],
    )?;
    assert_eq!(cloned.get("committed").and_then(Value::as_bool), Some(true));
    let omissions = cloned["not_copied"]
        .as_array()
        .context("missing omission list")?;
    assert_eq!(omissions.len(), 1);
    assert_eq!(cloned["overridden_on_request"].as_array().unwrap().len(), 1);
    let override_note = cloned["overridden_on_request"][0].as_str().unwrap();
    assert!(override_note.contains("host.root: overridden on request (source value:"));
    assert!(!override_note.contains("gents config"));
    let warning = cloned["prompt_warning"].as_str().unwrap();
    assert_eq!(warning.lines().count(), 1);
    assert!(!warning.contains("host root"));
    assert!(cloned["prompt_warning"]
        .as_str()
        .unwrap()
        .contains("config"));
    assert_eq!(omissions[0]["capability"], "self_config");
    assert!(omissions[0]["grant_command"]
        .as_str()
        .unwrap()
        .contains("--home"));

    let grant_command = omissions[0]["grant_command"].as_str().unwrap();
    assert!(!grant_command.contains("<HOME>"), "{grant_command}");
    let binary_dir = std::path::Path::new(cli_bin()).parent().unwrap();
    let path = format!(
        "{}:{}",
        binary_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let before = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "show",
            cloned["agent_did"].as_str().unwrap(),
            "--graphql",
            &graphql,
        ],
    )?;
    assert_eq!(
        before["resolved"]["tools"]["host"]["root"],
        override_root.to_str().unwrap()
    );
    assert!(warning.contains("not_copied[0].grant_command"));
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(grant_command)
        .current_dir(&home_dir)
        .env("PATH", &path)
        .env("HOME", &home_dir)
        .output()?;
    assert!(
        output.status.success(),
        "grant failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let cloned_id = cloned
        .get("agent_did")
        .and_then(Value::as_str)
        .context("clone output missing agent_did")?
        .to_string();
    assert!(
        cloned_id.starts_with("did:key:") && cloned_id != agent_did && cloned_id != node_did,
        "agent clone mints the clone its own DID: {cloned_id}"
    );

    let restored = run_cli_json(
        &home_dir,
        &["config", "agent", "show", &cloned_id, "--graphql", &graphql],
    )?;
    assert_eq!(
        restored["resolved"]["tools"]["self_config"]["enable_self_config"],
        true
    );
    assert_eq!(
        restored
            .pointer("/resolved/execution/execution_id")
            .and_then(Value::as_str),
        Some(execution_id),
        "a clone sharing the profile also shares the execution it names"
    );
    let mut expected = before["resolved"]["tools"].clone();
    expected["self_config"] = source_tools["self_config"].clone();
    assert_eq!(restored["resolved"]["tools"], expected);

    let graphql_clone = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "clone",
            &agent_did,
            "--graphql",
            &graphql,
            "--display-name",
            "GraphQL clone",
            "--profile-id",
            &profile_id,
            "--system-prompt",
            "Configure yourself and review the configuration.",
        ],
    )?;
    assert!(graphql_clone.get("prompt_warning").is_none());
    let omissions = graphql_clone["not_copied"].as_array().unwrap();
    assert_eq!(omissions.len(), 1);
    let command = omissions[0]["grant_command"].as_str().unwrap();
    assert!(command.contains("--graphql"));
    assert!(!command.contains("--home"));
    assert!(!command.contains("<HOME>"));
    assert!(omissions[0]["target_guidance"].is_null());
    let id = graphql_clone["agent_did"].as_str().unwrap();
    let before = run_cli_json(
        &home_dir,
        &["config", "agent", "show", id, "--graphql", &graphql],
    )?;
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(&home_dir)
        .env("PATH", &path)
        .env("HOME", &home_dir)
        .output()?;
    assert!(
        output.status.success(),
        "grant failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restored = run_cli_json(
        &home_dir,
        &["config", "agent", "show", id, "--graphql", &graphql],
    )?;
    let mut expected = before["resolved"]["tools"].clone();
    expected["self_config"] = source_tools["self_config"].clone();
    assert_eq!(restored["resolved"]["tools"], expected);

    let disabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "disable",
            &cloned_id,
            "--graphql",
            &graphql,
        ],
    )?;
    assert_eq!(
        disabled.get("committed").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        disabled.get("agent_did").and_then(Value::as_str),
        Some(cloned_id.as_str())
    );

    let cloned_show = run_cli_json(
        &home_dir,
        &["config", "agent", "show", &cloned_id, "--graphql", &graphql],
    )?;
    assert_eq!(
        cloned_show.get("enabled").and_then(Value::as_bool),
        Some(false)
    );

    let write_show = run_cli_json(
        &home_dir,
        &["config", "agent", "show", &agent_did, "--graphql", &graphql],
    )?;
    assert_eq!(
        write_show
            .get("resolved")
            .and_then(|resolved| resolved.get("preset_name"))
            .and_then(Value::as_str),
        Some("custom")
    );
    assert_eq!(
        write_show
            .get("resolved")
            .and_then(|resolved| resolved.get("profile"))
            .and_then(|profile| profile.get("profile_id"))
            .and_then(Value::as_str),
        Some(profile_id.as_str())
    );

    let readonly_created = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "create",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--display-name",
            "Readonly Agent",
            "--system-prompt",
            "Inspect the requested files and report findings without modifying them.",
            "--preset",
            "readonly",
            "--root",
            &tool_root,
            "--profile-id",
            &profile_id,
        ],
    )?;
    let readonly_id = readonly_created
        .get("agent_did")
        .and_then(Value::as_str)
        .context("create output missing agent_did")?
        .to_string();

    let plain_clone = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "clone",
            &readonly_id,
            "--graphql",
            &graphql,
            "--display-name",
            "Plain clone",
            "--profile-id",
            &profile_id,
        ],
    )?;
    assert!(plain_clone.get("not_copied").is_none());
    assert!(plain_clone.get("prompt_warning").is_none());

    let readonly_show = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "show",
            &readonly_id,
            "--graphql",
            &graphql,
        ],
    )?;
    assert_eq!(
        readonly_show
            .get("resolved")
            .and_then(|resolved| resolved.get("preset_name"))
            .and_then(Value::as_str),
        Some("readonly")
    );
    let _tools_id = readonly_show
        .pointer("/resolved/tools/tools_id")
        .and_then(Value::as_str)
        .context("show output missing tools_id")?
        .to_string();

    let mut tools = readonly_show["resolved"]["tools"].clone();
    tools["host"]["bash"]["allowed_argv_prefixes"] = serde_json::json!([["git", "status"]]);
    let tools_file = tempdir.path().join("tuned-tools.json");
    write_json_file(&tools_file, &tools)?;
    run_cli_json(
        &home_dir,
        &[
            "config",
            "tools",
            "set",
            "--graphql",
            &graphql,
            "--file",
            tools_file.to_str().unwrap(),
        ],
    )?;

    let tuned_show = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "show",
            &readonly_id,
            "--graphql",
            &graphql,
        ],
    )?;
    assert_eq!(
        tuned_show
            .get("resolved")
            .and_then(|resolved| resolved.get("preset_name"))
            .and_then(Value::as_str),
        Some("custom")
    );

            Ok(())
        })
        .await
}

#[nuclei::test(threads = 2)]
async fn agent_create_on_a_named_home_prints_a_grant_that_works_as_printed() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    std::fs::create_dir_all(&home_dir)?;
    let node_home = tempdir.path().join("second-node");
    let node_home_arg = node_home.to_str().context("node home utf8")?;

    let model_name = format!("mock-agent-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let graphql = graphql_url(port);
    let init = run_init_json(
        &home_dir,
        &[
            "--home",
            node_home_arg,
            "--node-name",
            &format!("cli-agent-home-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let profile_id = init
        .get("inference_profile_id")
        .and_then(Value::as_str)
        .context("init output missing inference_profile_id")?
        .to_string();
    let tool_root = init
        .get("tool_root")
        .and_then(Value::as_str)
        .context("init output missing tool_root")?
        .to_string();
    let (_serve, _) =
        spawn_server_with_ready_json(&home_dir, port, &["--home", node_home_arg], &[])?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    let created = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "create",
            "--home",
            node_home_arg,
            "--display-name",
            "Helper",
            "--system-prompt",
            "Inspect the requested files and report findings without modifying them.",
            "--preset",
            "readonly",
            "--root",
            &tool_root,
            "--profile-id",
            &profile_id,
        ],
    )?;
    let agent_did = created
        .get("agent_did")
        .and_then(Value::as_str)
        .context("create output missing agent_did")?
        .to_string();
    assert_eq!(
        created.pointer("/agent/node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert!(
        created.get("host_root_access").is_none(),
        "user agent create with published root grants reader in the same operation: {created}"
    );
    let granted_roots = created
        .get("granted_workspace_roots")
        .and_then(Value::as_array)
        .context("create output missing granted_workspace_roots")?;
    assert_eq!(granted_roots, &[Value::String(tool_root.clone())]);

    let root_show = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "show",
            &tool_root,
            "--home",
            node_home_arg,
        ],
    )?;
    let readers = root_show
        .pointer("/readers/agents")
        .and_then(Value::as_array)
        .context("workspace-root show missing readers.agents")?;
    assert!(
        readers
            .iter()
            .any(|entry| entry.as_str() == Some(agent_did.as_str())),
        "created agent must already be a reader of {tool_root}: {root_show}"
    );

    let shown = run_cli_json(
        &home_dir,
        &[
            "config",
            "agent",
            "show",
            &agent_did,
            "--home",
            node_home_arg,
        ],
    )?;
    assert_eq!(
        shown
            .pointer("/resolved/preset_name")
            .and_then(Value::as_str),
        Some("readonly")
    );
    assert_eq!(
        shown.pointer("/resolved/root").and_then(Value::as_str),
        Some(tool_root.as_str())
    );
    assert!(
        shown.pointer("/resolved/tools/updated_at").is_none(),
        "{shown}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn agent_tools_selects_owner_tools_through_the_desired_state_path() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    std::fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-agent-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &format!("cli-tools-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let profile_id = init
        .get("inference_profile_id")
        .and_then(Value::as_str)
        .context("init output missing inference_profile_id")?
        .to_string();
    let tool_root = init
        .get("tool_root")
        .and_then(Value::as_str)
        .context("init output missing tool_root")?
        .to_string();

    let (serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    serve
        .capturing(async {
            let created = run_cli_json(
                &home_dir,
                &[
                    "config",
                    "agent",
                    "create",
                    "--graphql",
                    &graphql,
                    "--node-did",
                    &node_did,
                    "--display-name",
                    "Tools Owner Test",
                    "--system-prompt",
                    "Inspect the requested files and report findings.",
                    "--preset",
                    "readonly",
                    "--root",
                    &tool_root,
                    "--profile-id",
                    &profile_id,
                ],
            )?;
            let agent_did = created
                .get("agent_did")
                .and_then(Value::as_str)
                .context("create output missing agent_did")?
                .to_string();

            let tools_file = tempdir.path().join("owner-tools.json");
            write_json_file(
                &tools_file,
                &serde_json::json!({
                    "tools_id": "owner-tools",
                    "node_did": &node_did,
                    "display_name": "Owner Tools",
                    "host": {
                        "files": {"mode": "ReadWrite"},
                        "bash": {"mode": "Unrestricted"}
                    },
                    "built_ins": {"enable_schema_tool": true}
                }),
            )?;
            run_cli_json(
                &home_dir,
                &[
                    "config",
                    "tools",
                    "set",
                    "--graphql",
                    &graphql,
                    "--file",
                    tools_file.to_str().unwrap(),
                ],
            )?;

            let selected = run_cli_json(
                &home_dir,
                &[
                    "config",
                    "agent",
                    "tools",
                    &agent_did,
                    "owner-tools",
                    "--graphql",
                    &graphql,
                    "--node-did",
                    &node_did,
                ],
            )?;
            assert_eq!(selected["node_did"].as_str(), Some(node_did.as_str()));
            assert_eq!(selected["agent_did"].as_str(), Some(agent_did.as_str()));
            assert_eq!(selected["tools_id"], "owner-tools");

            let shown = run_cli_json(
                &home_dir,
                &["config", "agent", "show", &agent_did, "--graphql", &graphql],
            )?;
            assert_eq!(shown["resolved"]["tools"]["tools_id"], "owner-tools");
            assert_eq!(
                shown["resolved"]["tools"]["built_ins"]["enable_schema_tool"],
                true
            );
            Ok(())
        })
        .await
}
