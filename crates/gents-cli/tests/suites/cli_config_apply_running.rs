use crate::support::*;

use anyhow::{Context, Result};
use serde_json::Value;

#[nuclei::test(threads = 2)]
async fn config_apply_reconciles_running_context_without_restart() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let root = tempdir.path().join("config");
    let runtime = CliServedMockHome::builder("running-apply")
        .node_name("running-apply")
        .recover_stolen_port()
        .boot()
        .await?;
    let home = runtime.home_dir();
    run_cli_text(
        home,
        &[
            "config",
            "export",
            "--root",
            root.to_str().unwrap(),
            "--graphql",
            runtime.graphql(),
            "--node-did",
            runtime.node_did(),
        ],
    )?;
    let path = root.join("pack_config.json");
    let mut config = read_json_file(&path)?;
    let context_id = config["contexts"][0]["context_id"]
        .as_str()
        .context("context id")?
        .to_string();
    config["contexts"][0]["system_prompt"] = Value::String("updated live prompt".to_string());
    write_json_file(&path, &config)?;
    run_cli_json(
        home,
        &[
            "config",
            "apply",
            "--root",
            root.to_str().unwrap(),
            "--graphql",
            runtime.graphql(),
        ],
    )?;
    let response = graphql_query(
        runtime.graphql(),
        &format!(
            r#"{{ AgentContext(filter: {{ context_id: {{ _eq: "{}" }} }}, limit: 1) {{ system_prompt }} }}"#,
            escape_graphql_string(&context_id)
        ),
    )
    .await?;
    assert_eq!(
        first_graphql_row(&response, "AgentContext")?["system_prompt"],
        "updated live prompt"
    );
    Ok(())
}
