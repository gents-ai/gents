use crate::support::*;

use std::{fs, time::Duration};

use anyhow::{Context, Result};
use serde_json::json;

#[nuclei::test(threads = 2)]
async fn config_tools_list_show_and_remove_canonical_document() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home = tempdir.path().join("home");
    fs::create_dir_all(&home)?;
    let port = allocate_port()?;
    let graphql = graphql_url(port);
    let init = run_init_json(
        &home,
        &[
            "--node-name",
            "crud-agent",
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "m",
        ],
    )?;
    let owner = node_did_from_init(&init)?;
    let mut server = spawn_server(&home, port)?;
    wait_for_port(port, &mut server)?;
    wait_for_runtime_ready(&graphql, &owner, Duration::from_secs(30)).await?;

    let file = tempdir.path().join("tools.json");
    write_json_file(
        &file,
        &json!({"node_did":owner,"tools_id":"extra-tools","built_ins":{"enable_goal_tools":true}}),
    )?;
    run_cli_json(
        &home,
        &[
            "config",
            "tools",
            "set",
            "--graphql",
            &graphql,
            "--file",
            file.to_str().unwrap(),
        ],
    )?;
    assert_list_show_rm(&home, &graphql, "tools", "Tools", "tools_id", "extra-tools").await?;

    let profile = init["inference_profile_id"]
        .as_str()
        .context("init reports its profile")?;
    let shown = run_cli_json(
        &home,
        &["config", "profile", "show", "--graphql", &graphql, profile],
    )?;
    let backend = shown["backend_id"].as_str().context("profile backend")?;
    let remove = |command: &str, id: &str| {
        run_cli_failure_stderr(&home, &["config", command, "rm", "--graphql", &graphql, id])
    };
    let in_use = remove("backend", backend)?;
    assert!(
        in_use.contains("refused: after the delete, InferenceProfile")
            && in_use.contains("Next: gents config profile show "),
        "{in_use}"
    );
    for (command, next) in [
        ("backend", "Next: gents config backend list"),
        ("profile", "Next: gents config profile list"),
        ("tools", "Next: gents config tools list"),
    ] {
        let missing = remove(command, "absent")?;
        assert!(missing.contains(next), "{command}: {missing}");
    }
    let contexts = graphql_query(&graphql, "{ AgentContext { tools_id } }").await?;
    let selected = contexts["data"]["AgentContext"]
        .as_array()
        .context("agent contexts")?
        .iter()
        .find_map(|context| context["tools_id"].as_str().filter(|id| !id.is_empty()))
        .context("a Tools document referenced by an AgentContext")?;
    let selected = remove("tools", selected)?;
    assert!(
        selected.contains("Next: gents utils data query find --collection AgentContext"),
        "the reference to correct is the Context's, not the Tools': {selected}"
    );
    drop(server);
    Ok(())
}

async fn assert_list_show_rm(
    home: &std::path::Path,
    graphql: &str,
    command: &str,
    collection: &str,
    unique_field: &str,
    id: &str,
) -> Result<()> {
    let list = run_cli_json(
        home,
        &[
            "config",
            command,
            "list",
            "--graphql",
            graphql,
            "--output",
            "json",
        ],
    )?;
    assert!(list["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row[unique_field] == id));
    let shown = run_cli_json(home, &["config", command, "show", "--graphql", graphql, id])?;
    assert_eq!(shown[unique_field], id);
    assert_eq!(
        run_cli_json(home, &["config", command, "rm", "--graphql", graphql, id])?["deleted"],
        1
    );
    let response = graphql_query(
        graphql,
        &format!(r#"{{ {collection}(filter: {{ {unique_field}: {{ _eq: "{}" }} }}) {{ {unique_field} }} }}"#, escape_graphql_string(id)),
    ).await?;
    assert!(response["data"][collection]
        .as_array()
        .is_some_and(Vec::is_empty));
    Ok(())
}
