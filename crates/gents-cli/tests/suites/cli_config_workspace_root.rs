use crate::support::*;

use std::fs;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn workspace_root_set_list_show_rm_round_trip() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-workspace-root-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-workspace-root-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);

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
    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    // `gents init` publishes the home's own tool root; the assertions below
    // concern only the roots this test sets.
    let init_roots = enabled_root_paths(&graphql).await?;

    let relative_rejection = run_cli_failure_stderr(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "set",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--path",
            "relative/workspace",
        ],
    )?;
    assert!(
        relative_rejection.contains("is not absolute")
            && relative_rejection.contains("Next: gents config workspace-root set --help"),
        "{relative_rejection}"
    );

    let enabled_root = tempdir.path().join("does_not_exist_yet/enabled_root");
    let enabled_root_str = enabled_root.to_str().context("enabled root utf8")?;
    let disabled_root = tempdir.path().join("disabled_root");
    fs::create_dir_all(&disabled_root)?;
    let disabled_root_str = disabled_root.to_str().context("disabled root utf8")?;

    let set_enabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "set",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--path",
            enabled_root_str,
            "--display-name",
            "Enabled Root",
        ],
    )?;
    assert_eq!(
        set_enabled.get("enabled").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        set_enabled.get("root_path").and_then(Value::as_str),
        Some(enabled_root_str)
    );

    let set_disabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "set",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--path",
            disabled_root_str,
            "--display-name",
            "Disabled Root",
            "--disabled",
        ],
    )?;
    assert_eq!(
        set_disabled.get("enabled").and_then(Value::as_bool),
        Some(false)
    );

    let list = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "list",
            "--graphql",
            &graphql,
            "--output",
            "json",
        ],
    )?;
    let items = list
        .get("items")
        .and_then(Value::as_array)
        .context("workspace-root list must include items")?;
    let enabled_row = items
        .iter()
        .find(|row| row.get("root_path").and_then(Value::as_str) == Some(enabled_root_str))
        .ok_or_else(|| anyhow!("list missing enabled root: {list}"))?;
    assert_eq!(
        enabled_row.get("enabled").and_then(Value::as_bool),
        Some(true)
    );
    let disabled_row = items
        .iter()
        .find(|row| row.get("root_path").and_then(Value::as_str) == Some(disabled_root_str))
        .ok_or_else(|| anyhow!("list missing disabled root: {list}"))?;
    assert_eq!(
        disabled_row.get("enabled").and_then(Value::as_bool),
        Some(false)
    );

    let show = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "show",
            "--graphql",
            &graphql,
            disabled_root_str,
        ],
    )?;
    assert_eq!(
        show.get("display_name").and_then(Value::as_str),
        Some("Disabled Root")
    );
    assert_eq!(show.get("enabled").and_then(Value::as_bool), Some(false));
    // `show` states who may run host tools under the root: a root no Agent
    // reads is the `workspace_root_reader_missing` cause, so an operator sees
    // the empty set here rather than a failed request later.
    assert_eq!(
        show.pointer("/readers/state").and_then(Value::as_str),
        Some("known"),
        "show carries the root's readers: {show}"
    );
    assert!(
        show.pointer("/readers/agents")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty),
        "no Agent has been granted this root: {show}"
    );

    // The table is the shape a person reads: the root, whether it is enabled,
    // and its readers — with the empty set said in words.
    let table = run_cli_text(
        &home_dir,
        &["config", "workspace-root", "list", "--graphql", &graphql],
    )?;
    assert!(table.contains("ROOT"), "{table}");
    assert!(table.contains("ENABLED"), "{table}");
    assert!(table.contains("READERS"), "{table}");
    assert!(
        table.contains("(no reader: host tools cannot start)"),
        "the table says what an empty reader set means: {table}"
    );

    let enabled_paths = enabled_root_paths(&graphql)
        .await?
        .into_iter()
        .filter(|path| !init_roots.contains(path))
        .collect::<Vec<_>>();
    assert_eq!(
        enabled_paths,
        vec![enabled_root_str.to_owned()],
        "allowed_roots' enabled-filter source must publish only the enabled root"
    );

    let reset_disabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "set",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--path",
            disabled_root_str,
            "--display-name",
            "Re-enabled Root",
            "--enabled",
        ],
    )?;
    assert_eq!(
        reset_disabled.get("enabled").and_then(Value::as_bool),
        Some(true)
    );
    let show_reset = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "show",
            "--graphql",
            &graphql,
            disabled_root_str,
        ],
    )?;
    assert_eq!(
        show_reset.get("display_name").and_then(Value::as_str),
        Some("Re-enabled Root"),
        "update branch must overwrite mutable fields on the existing row"
    );
    let mut both_paths = enabled_root_paths(&graphql)
        .await?
        .into_iter()
        .filter(|path| !init_roots.contains(path))
        .collect::<Vec<_>>();
    both_paths.sort_unstable();
    let mut expected_paths = vec![enabled_root_str.to_owned(), disabled_root_str.to_owned()];
    expected_paths.sort_unstable();
    assert_eq!(
        both_paths, expected_paths,
        "re-enabling via set must update the existing row, not mint a duplicate"
    );

    let rm_enabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "rm",
            "--graphql",
            &graphql,
            enabled_root_str,
        ],
    )?;
    assert_eq!(rm_enabled.get("deleted").and_then(Value::as_u64), Some(1));

    let rm_disabled = run_cli_json(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "rm",
            "--graphql",
            &graphql,
            disabled_root_str,
        ],
    )?;
    assert_eq!(rm_disabled.get("deleted").and_then(Value::as_u64), Some(1));

    let second_rm = run_cli_failure_stderr(
        &home_dir,
        &[
            "config",
            "workspace-root",
            "rm",
            "--graphql",
            &graphql,
            enabled_root_str,
        ],
    )?;
    assert!(
        second_rm.contains("no published workspace root at")
            && second_rm.contains("Next: gents config workspace-root list"),
        "{second_rm}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn workspace_root_set_respects_home_flag_over_default_home() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let default_home = tempdir.path().join("default-home");
    let scratch_home = tempdir.path().join("scratch-home");
    fs::create_dir_all(&default_home)?;
    fs::create_dir_all(&scratch_home)?;

    let model_name = format!("mock-workspace-root-home-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let default_port = allocate_port()?;
    let default_init = run_init_json(
        &default_home,
        &[
            "--node-name",
            "default-node",
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let default_node_did = node_did_from_init(&default_init)?;
    let default_graphql = graphql_url(default_port);
    let mut default_serve = spawn_server(&default_home, default_port)?;
    wait_for_port(default_port, &mut default_serve)?;
    wait_for_runtime_ready(
        &default_graphql,
        &default_node_did,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    let scratch_port = allocate_port()?;
    let scratch_home_str = scratch_home.to_str().context("scratch home utf8")?;
    let scratch_init = run_init_json(
        &default_home,
        &[
            "--home",
            scratch_home_str,
            "--node-name",
            "scratch-node",
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let scratch_node_did = node_did_from_init(&scratch_init)?;
    let scratch_graphql = graphql_url(scratch_port);
    let mut scratch_serve = spawn_server_with_env(
        &default_home,
        scratch_port,
        &["--home", scratch_home_str],
        &[],
    )?;
    wait_for_port(scratch_port, &mut scratch_serve)?;
    wait_for_runtime_ready(
        &scratch_graphql,
        &scratch_node_did,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    wait_for_runtime_state_graphql(
        &scratch_home,
        &scratch_graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    let scratch_root = tempdir.path().join("scratch_workspace");
    fs::create_dir_all(&scratch_root)?;
    let scratch_root_str = scratch_root.to_str().context("scratch root utf8")?;

    let set_receipt = run_cli_json(
        &default_home,
        &[
            "config",
            "workspace-root",
            "set",
            "--home",
            scratch_home_str,
            "--node-did",
            &scratch_node_did,
            "--path",
            scratch_root_str,
            "--display-name",
            "Scratch Root",
        ],
    )?;
    assert_eq!(
        set_receipt.get("root_path").and_then(Value::as_str),
        Some(scratch_root_str)
    );
    assert_eq!(
        set_receipt.get("enabled").and_then(Value::as_bool),
        Some(true)
    );

    let scratch_roots = enabled_root_paths(&scratch_graphql).await?;
    assert!(
        scratch_roots.iter().any(|path| path == scratch_root_str),
        "scratch node must publish the new root: {scratch_roots:?}"
    );
    let default_roots = enabled_root_paths(&default_graphql).await?;
    assert!(
        !default_roots.iter().any(|path| path == scratch_root_str),
        "default home must remain untouched when --home targets scratch node: {default_roots:?}"
    );

    Ok(())
}

async fn enabled_root_paths(graphql: &str) -> Result<Vec<String>> {
    let response = graphql_query(
        graphql,
        r#"{ WorkspaceRoot(filter: { enabled: { _eq: true } }) { root_path } }"#,
    )
    .await?;
    Ok(response
        .get("data")
        .and_then(|data| data.get("WorkspaceRoot"))
        .and_then(Value::as_array)
        .context("WorkspaceRoot query must return an array")?
        .iter()
        .filter_map(|row| row.get("root_path").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}
