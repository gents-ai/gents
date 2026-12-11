use crate::support::*;

use anyhow::{Context, Result};
use serde_json::Value;

#[nuclei::test(threads = 2)]
async fn config_apply_updates_backend_from_canonical_bundle_over_graphql() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let root = tempdir.path().join("config");
    let runtime = CliServedMockHome::builder("graphql-apply")
        .node_name("graphql-apply")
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
        ],
    )?;
    let path = root.join("pack_config.json");
    let mut config = read_json_file(&path)?;
    let backend_id = config["inference_backends"][0]["backend_id"]
        .as_str()
        .context("exported backend id")?
        .to_string();
    let updated_endpoint = "http://127.0.0.1:9200/v1";
    config["inference_backends"][0]["endpoint"] = Value::String(updated_endpoint.to_string());
    write_json_file(&path, &config)?;

    let applied = run_cli_json(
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
    assert_eq!(applied["applied"]["inference_backends"], 1);
    let response = graphql_query(
        runtime.graphql(),
        &format!(
            r#"{{ InferenceBackendMetadata(filter: {{ backend_id: {{ _eq: "{}" }} }}, limit: 1) {{ endpoint }} }}"#,
            escape_graphql_string(&backend_id)
        ),
    )
    .await?;
    assert_eq!(
        first_graphql_row(&response, "InferenceBackendMetadata")?["endpoint"],
        updated_endpoint
    );
    Ok(())
}
