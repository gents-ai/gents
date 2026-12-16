use crate::support::*;

use std::fs;

use anyhow::Result;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn config_export_writes_one_canonical_bundle() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let home = tempdir.path().join("home");
    let root = tempdir.path().join("export");
    fs::create_dir_all(&home)?;
    let model = format!("export-model-{}", Uuid::new_v4().simple());
    let endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        &home,
        &[
            "--node-name",
            "export-agent",
            "--model-name",
            &model,
            "--inference-url",
            endpoint.endpoint(),
        ],
    )?;
    let owner = node_did_from_init(&init)?;

    run_cli_text(
        &home,
        &["config", "export", "--root", root.to_str().unwrap()],
    )?;
    let config = read_json_file(&root.join("pack_config.json"))?;
    assert_eq!(config["node"]["node_did"], owner);
    assert_eq!(config["contexts"].as_array().map(Vec::len), Some(1));
    assert_eq!(config["tools"].as_array().map(Vec::len), Some(2));
    assert!(config.get("format").is_none());
    assert!(config.get("exported_at").is_none());
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn config_export_apply_round_trips_canonical_context_documents() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let home = tempdir.path().join("home");
    let root = tempdir.path().join("export");
    fs::create_dir_all(&home)?;
    run_init_json(&home, &["--node-name", "roundtrip-agent"])?;
    run_cli_text(
        &home,
        &["config", "export", "--root", root.to_str().unwrap()],
    )?;

    let path = root.join("pack_config.json");
    let mut config = read_json_file(&path)?;
    config["contexts"][0]["system_prompt"] = serde_json::json!("Round-trip canonical context.");
    write_json_file(&path, &config)?;

    let applied = run_cli_json(
        &home,
        &["config", "apply", "--root", root.to_str().unwrap()],
    )?;
    assert_eq!(applied["applied"]["contexts"], 1);

    let second = tempdir.path().join("reexport");
    run_cli_text(
        &home,
        &["config", "export", "--root", second.to_str().unwrap()],
    )?;
    let exported = read_json_file(&second.join("pack_config.json"))?;
    let prompt_path = exported["contexts"][0]["system_prompt"]
        .as_str()
        .expect("exported context prompt path");
    assert_eq!(
        fs::read_to_string(second.join(prompt_path.trim_start_matches("./")))?,
        "Round-trip canonical context."
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn config_export_apply_round_trips_home_tool_settings() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let source = tempdir.path().join("source");
    let source_home = source.join(".gents");
    let target = tempdir.path().join("target");
    let target_home = target.join(".gents");
    let workspace = tempdir.path().join("workspace");
    let root = tempdir.path().join("export");
    fs::create_dir_all(&source)?;
    fs::create_dir_all(&target)?;
    fs::create_dir_all(&workspace)?;

    let init = run_init_json(
        &source,
        &[
            "--node-name",
            "export-home",
            "--write",
            "--tool-root",
            workspace.to_str().unwrap(),
        ],
    )?;
    let tool_root = init["tool_root"]
        .as_str()
        .expect("initialized tool root")
        .to_owned();
    run_cli_text(
        &source,
        &["config", "export", "--root", root.to_str().unwrap()],
    )?;
    let exported_home = read_json_file(&root.join("home.json"))?;
    assert_eq!(exported_home["tool_ceiling"], "Readwrite");
    assert_eq!(exported_home["tool_root"], tool_root);

    run_init_json(&target, &["--node-name", "target-home"])?;
    let before = read_json_file(&target_home.join("init.json"))?;
    assert_ne!(before["tool_ceiling"], exported_home["tool_ceiling"]);
    assert_ne!(before["tool_root"], exported_home["tool_root"]);

    let applied = run_cli_json(
        &target,
        &[
            "config",
            "apply",
            "--root",
            root.to_str().unwrap(),
            "--bind-node-did",
            "home",
            "--force-rebind-concrete-did",
        ],
    )?;
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["changed"], true);
    let after = read_json_file(&target_home.join("init.json"))?;
    assert_eq!(after["tool_ceiling"], exported_home["tool_ceiling"]);
    assert_eq!(after["tool_root"], exported_home["tool_root"]);
    assert!(source_home.join("init.json").is_file());

    fs::remove_file(root.join("home.json"))?;
    let stderr = run_cli_failure_stderr(
        &target,
        &["config", "apply", "--root", root.to_str().unwrap()],
    )?;
    assert!(stderr.contains("tool_ceiling"), "{stderr}");
    assert!(stderr.contains("tool_root"), "{stderr}");
    Ok(())
}
