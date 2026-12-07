use super::*;
use crate::cli::{PackDriftArgs, PackInstallArgs, ScopeArgs};
use crate::commands::pack::test_support::{assets_pack_dir, fixture_dir};
use crate::output_format::OutputFormat;
use gents_pack::pack::HomePackInstall;
use serde_json::json;

async fn selected_agent(access: &gents_store::config_client::ConfigAccess, owner: &str) -> String {
    let value = access.execute(&format!("{{ DefaultAgentSelection(filter: {{ node_did: {{ _eq: \"{}\" }} }}, limit: 1) {{ default_agent_did }} }}", gents_store::graphql::escape_graphql_string(owner))).await.unwrap();
    value["data"]["DefaultAgentSelection"][0]["default_agent_did"]
        .as_str()
        .expect("initialized default agent")
        .to_owned()
}

fn scope(home: &Path) -> ScopeArgs {
    ScopeArgs {
        home: Some(home.to_path_buf()),
        graphql: None,
        node_did: None,
    }
}

async fn install(home: &Path, package: String) -> anyhow::Result<Value> {
    crate::request_helpers::capture_report(super::super::install(PackInstallArgs {
        package,
        inference_slots: Vec::new(),
        dependency_variables: Vec::new(),
        bind_agents: Vec::new(),
        preview: false,
        scope: scope(home),
        output: OutputFormat::Json,
        force_rebind_concrete_did: false,
        registry: None,
        drift: PackDriftArgs::default(),
        grant_authority: false,
        wire: Vec::new(),
        expect_digest: None,
        root_agents: None,
        move_pin_tools: Vec::new(),
        explicit: true,
    }))
    .await
    .map_err(gents_pack::pack::PackChangeError::into_anyhow)
}

async fn remove_pkg(home: &Path, package: &str) -> anyhow::Result<Value> {
    crate::request_helpers::capture_report(remove(PackRemoveArgs {
        package: package.to_owned(),
        scope: scope(home),
        drift: PackDriftArgs::default(),
    }))
    .await
    .map_err(gents_pack::pack::PackChangeError::into_anyhow)
}

fn assets_fixture_spec() -> String {
    fixture_dir("assets_fixture").to_str().unwrap().to_owned()
}

#[tokio::test]
async fn unconfigured_home_distinguishes_no_node_from_unobserved_node() {
    let home = tempfile::tempdir().unwrap();
    let guard = gents_pack::plugin::store::try_lock_store(home.path()).unwrap();
    super::ensure_home_plugins_unreferenced(home.path(), &BTreeSet::new(), &guard)
        .await
        .unwrap();
    // A fresh home with neither init.json nor data/ has no node
    // (`NoNode`), so plugins installed there can be retired cleanly.
    super::ensure_home_plugins_unreferenced(
        home.path(),
        &BTreeSet::from(["acme/plugin".to_owned()]),
        &guard,
    )
    .await
    .unwrap();
    // Once a node store directory exists without init.json, the home is
    // `Unobserved` and refuses retirement rather than assuming no Tools exist.
    std::fs::create_dir_all(gents_store::local::home::default_data_dir(home.path())).unwrap();
    let error = super::ensure_home_plugins_unreferenced(
        home.path(),
        &BTreeSet::from(["acme/plugin".to_owned()]),
        &guard,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<gents_pack::pack::PackRemovalError>(),
        Some(gents_pack::pack::PackRemovalError::NodeUnobserved)
    ));
}

#[tokio::test]
async fn a_bundled_assets_pack_removes_without_a_node() {
    let home = tempfile::tempdir().unwrap();
    let installed = install(home.path(), assets_fixture_spec()).await.unwrap();
    let assets = Path::new(installed["installed_assets"].as_str().unwrap());
    assert!(assets.is_dir());
    assert!(
        !home.path().join("data").exists(),
        "install never opens a node"
    );

    let removed = remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap();
    assert!(!assets.exists());
    assert!(
        !home.path().join("data").exists(),
        "removal never opens a node"
    );
    assert_eq!(
        removed["removed"]["assets"].as_array().unwrap().len(),
        1,
        "{removed}"
    );

    let error = remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("is not installed"));
}

#[tokio::test]
async fn an_assets_pack_from_a_directory_releases_its_archive() {
    let home = tempfile::tempdir().unwrap();
    let installed = install(home.path(), assets_fixture_spec()).await.unwrap();
    let digest = installed["digest"].as_str().unwrap().to_owned();
    let store = gents_pack::pack::store::PackStore::new(home.path());
    assert!(store.contains(&digest).unwrap());

    remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap();
    assert!(
        !store.contains(&digest).unwrap(),
        "the imported archive is released once nothing references it"
    );
}

#[tokio::test]
async fn a_cache_version_with_runs_is_retained_and_reported() {
    let home = tempfile::tempdir().unwrap();
    let installed = install(home.path(), assets_fixture_spec()).await.unwrap();
    let assets = Path::new(installed["installed_assets"].as_str().unwrap());
    std::fs::create_dir(assets.join("runs")).unwrap();

    let removed = remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap();
    assert!(
        assets.exists(),
        "a cache version with run history is kept, not deleted"
    );
    let retained = removed["removed"]["retained"].as_array().unwrap();
    assert_eq!(retained.len(), 1, "{retained:?}");
    assert_eq!(retained[0]["reason"], "holds run history");

    let error = remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("is not installed"));
}

#[tokio::test]
async fn a_busy_cache_lock_fails_removal_loudly() {
    let home = tempfile::tempdir().unwrap();
    let installed = install(home.path(), assets_fixture_spec()).await.unwrap();
    let assets = Path::new(installed["installed_assets"].as_str().unwrap());
    let parent = assets.parent().unwrap();
    let lock = gents_pack::pack::materialize::lock_exclusive(parent).unwrap();

    let error = remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("pack cache is in use"),
        "{error:#}"
    );

    drop(lock);
    remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .expect("the record was untouched by the failed attempt");
}

#[tokio::test]
async fn same_name_assets_have_independent_removal_locks() {
    let home = tempfile::tempdir().unwrap();
    let mut roots = Vec::new();
    for namespace in ["acme", "zeta"] {
        let dir = assets_pack_dir(namespace, "tools", "1.0.0");
        let installed = install(home.path(), dir.path().to_str().unwrap().to_owned())
            .await
            .unwrap();
        roots.push(std::path::PathBuf::from(
            installed["installed_assets"].as_str().unwrap(),
        ));
    }
    let _lease = gents_store::local::file_lock::FileLock::shared(
        gents_pack::pack::materialize::cache_lock(roots[1].parent().unwrap()).unwrap(),
    )
    .unwrap();

    remove_pkg(home.path(), "acme/tools").await.unwrap();
    assert!(!roots[0].exists());
    assert!(roots[1].exists());
    let error = remove_pkg(home.path(), "zeta/tools").await.unwrap_err();
    assert!(format!("{error:#}").contains("pack cache is in use"));
    assert!(
        gents_pack::pack::read_home_install(home.path(), "zeta/tools")
            .unwrap()
            .is_some()
    );
}

async fn install_unscoped_assets(home: &Path, package: String) -> HomePackInstall {
    let installed = install(home, package).await.unwrap();
    let root = Path::new(installed["installed_assets"].as_str().unwrap());
    let mut record: HomePackInstall = serde_json::from_value(installed["record"].clone()).unwrap();
    let (_, name) = gents_pack::pack::registry::split_pack_coordinate(&record.coordinate);
    record.assets = format!(
        "packs/{name}/{}",
        gents_pack::pack::archive::digest_hex(&record.digest).unwrap()
    );
    let recorded_root = home.join(&record.assets);
    super::super::test_support::copy_tree(root, &recorded_root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    gents_pack::pack::write_home_install(home, &record).unwrap();
    record
}

#[tokio::test]
async fn recorded_unscoped_assets_use_their_original_lock_and_retention_rules() {
    let home = tempfile::tempdir().unwrap();
    let record = install_unscoped_assets(home.path(), assets_fixture_spec()).await;
    let root = home.path().join(&record.assets);
    let _lease = gents_store::local::file_lock::FileLock::shared(
        gents_pack::pack::materialize::cache_lock(root.parent().unwrap()).unwrap(),
    )
    .unwrap();
    let error = remove_pkg(home.path(), &record.coordinate)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("pack cache is in use"));
    assert!(root.exists());
}

#[tokio::test]
async fn recorded_unscoped_runs_are_retained_without_relocating_them() {
    let home = tempfile::tempdir().unwrap();
    let record = install_unscoped_assets(home.path(), assets_fixture_spec()).await;
    let root = home.path().join(&record.assets);
    std::fs::create_dir(root.join("runs")).unwrap();
    let removed = remove_pkg(home.path(), &record.coordinate).await.unwrap();
    assert_eq!(
        removed["removed"]["retained"][0]["reason"],
        "holds run history"
    );
    assert!(root.join("runs").exists());
}

#[tokio::test]
async fn recorded_unscoped_assets_are_released_after_verifying_their_contents() {
    let home = tempfile::tempdir().unwrap();
    let record = install_unscoped_assets(home.path(), assets_fixture_spec()).await;
    remove_pkg(home.path(), &record.coordinate).await.unwrap();
    assert!(!home.path().join(&record.assets).exists());
}

#[tokio::test]
async fn removing_a_materialized_pack_preserves_a_digest_named_namespace() {
    let home = tempfile::tempdir().unwrap();
    let dir = (0..64)
        .find_map(|version| {
            let dir = assets_pack_dir("fixture", "materialized", &format!("1.0.{version}"));
            let pack = super::super::test_support::local_pack_source(dir.path(), home.path());
            let namespace = gents_pack::pack::archive::digest_hex(pack.digest()).unwrap();
            gents_documents::pack_spec::is_valid_pack_name(namespace).then_some(dir)
        })
        .expect("a pack digest beginning with a letter");
    let record =
        install_unscoped_assets(home.path(), dir.path().to_str().unwrap().to_owned()).await;
    let namespace = gents_pack::pack::archive::digest_hex(&record.digest).unwrap();
    let other = assets_pack_dir(namespace, "tools", "1.0.0");
    let installed = install(home.path(), other.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let root = Path::new(installed["installed_assets"].as_str().unwrap());
    std::fs::create_dir(root.join("runs")).unwrap();
    let _lease = gents_store::local::file_lock::FileLock::shared(
        gents_pack::pack::materialize::cache_lock(root.parent().unwrap()).unwrap(),
    )
    .unwrap();

    remove_pkg(home.path(), &record.coordinate).await.unwrap();
    assert!(root.join("runs").is_dir());
    assert!(root.join("manifest.json").is_file());
    assert!(
        gents_pack::pack::read_home_install(home.path(), &format!("{namespace}/tools"))
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn releasing_an_unpacked_pack_preserves_recorded_runs_on_every_release() {
    let home = tempfile::tempdir().unwrap();
    let dir = assets_pack_dir("fixture", "unpacked", "1.0.0");
    let record =
        install_unscoped_assets(home.path(), dir.path().to_str().unwrap().to_owned()).await;
    let root = home.path().join(&record.assets);
    std::fs::create_dir(root.join("runs")).unwrap();
    std::fs::write(root.join("runs/receipt.json"), "retained").unwrap();

    let removed = remove_pkg(home.path(), &record.coordinate).await.unwrap();
    assert_eq!(
        removed["removed"]["retained"][0]["reason"],
        "holds run history"
    );
    assert_eq!(removed["removed"]["archives"], json!([record.digest]));
    let store = gents_pack::pack::store::PackStore::new(home.path());
    assert!(!store.contains(&record.digest).unwrap());
    assert!(store.lookup("fixture", "unpacked", None).unwrap().is_none());
    assert!(!store.release(&record.digest).unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join("runs/receipt.json")).unwrap(),
        "retained"
    );
    assert!(root.join("manifest.json").is_file());
}

#[tokio::test]
async fn unscoped_receipts_cannot_release_another_namespace_or_modified_assets() {
    let home = tempfile::tempdir().unwrap();
    let record = install_unscoped_assets(home.path(), assets_fixture_spec()).await;
    let mut forged = record.clone();
    forged.coordinate = "other/assets_fixture".to_owned();
    gents_pack::pack::write_home_install(home.path(), &forged).unwrap();
    let error = remove_pkg(home.path(), &forged.coordinate)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("digest belongs to a different pack"));
    assert!(
        gents_pack::pack::read_home_install(home.path(), &forged.coordinate)
            .unwrap()
            .is_some()
    );

    let root = home.path().join(&record.assets);
    std::fs::write(root.join("README.md"), "changed").unwrap();
    let error = remove_pkg(home.path(), &record.coordinate)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("does not match"));
    assert!(root.exists());
}

#[tokio::test]
async fn forged_asset_paths_do_not_release_files_or_install_receipts() {
    let home = tempfile::tempdir().unwrap();
    install(home.path(), assets_fixture_spec()).await.unwrap();
    let record = gents_pack::pack::read_home_install(home.path(), "fixture/assets_fixture")
        .unwrap()
        .unwrap();
    for assets in [
        home.path()
            .join(&record.assets)
            .to_string_lossy()
            .into_owned(),
        record.assets.replace("/fixture/", "/other/"),
        format!("../{}", record.assets),
        "packs/store".to_owned(),
    ] {
        let mut forged = record.clone();
        forged.assets = assets;
        gents_pack::pack::write_home_install(home.path(), &forged).unwrap();
        let error = remove_pkg(home.path(), &record.coordinate)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("recorded asset path"));
        assert!(home.path().join(&record.assets).exists());
        assert!(
            gents_pack::pack::read_home_install(home.path(), &record.coordinate)
                .unwrap()
                .is_some()
        );
    }
}

fn plugin_pack_dir(
    namespace: &str,
    pack_name: &str,
    plugin_name: &str,
    afb: &[u8],
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": pack_name,
        "namespace": namespace,
        "version": "1.0.0",
        "description": "a test plugins pack",
        "authors": [namespace],
        "tags": [],
        "kind": "plugins",
        "assets": ["README.md", format!("plugins/{plugin_name}.afb")],
        "plugins": [{
            "name": plugin_name,
            "description": "test",
            "artifact": format!("plugins/{plugin_name}.afb"),
            "language": "rust",
            "input_schema": {"type": "object"},
        }],
    });
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# test plugins pack").unwrap();
    std::fs::create_dir_all(dir.path().join("plugins")).unwrap();
    std::fs::write(
        dir.path()
            .join("plugins")
            .join(format!("{plugin_name}.afb")),
        afb,
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn a_plugins_pack_retires_on_uninitialized_home_and_refuses_when_node_is_unobserved() {
    let home = tempfile::tempdir().unwrap();
    let afb = build_shared_plugin(b"{}");
    let digest_hex = {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(&afb))
    };

    let acme = plugin_pack_dir("acme", "tools", "shared", &afb);
    let zeta = plugin_pack_dir("zeta", "tools", "shared", &afb);
    install(home.path(), acme.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    install(home.path(), zeta.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    assert!(gents_pack::plugin::store::read_bytes(home.path(), &digest_hex).is_ok());

    // Partial node state (data/ without init.json) is `Unobserved` and refuses.
    let data_dir = gents_store::local::home::default_data_dir(home.path());
    std::fs::create_dir_all(&data_dir).unwrap();
    let error = remove_pkg(home.path(), "acme/tools").await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<gents_pack::pack::PackRemovalError>(),
        Some(gents_pack::pack::PackRemovalError::NodeUnobserved)
    ));
    assert!(
        gents_pack::pack::read_home_install(home.path(), "acme/tools")
            .unwrap()
            .is_some()
    );
    assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "shared").is_ok());

    // Without node state (`NoNode`), removing acme/tools retires acme/shared while
    // keeping shared bytes until zeta/tools is also removed.
    std::fs::remove_dir_all(&data_dir).unwrap();
    let removed_acme = remove_pkg(home.path(), "acme/tools").await.unwrap();
    assert_eq!(
        removed_acme["removed"]["archives"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        gents_pack::pack::read_home_install(home.path(), "acme/tools")
            .unwrap()
            .is_none()
    );
    assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "shared").is_err());
    assert!(
        gents_pack::plugin::store::read_bytes(home.path(), &digest_hex).is_ok(),
        "shared bytes stay while zeta/shared still references them"
    );

    let removed_zeta = remove_pkg(home.path(), "zeta/tools").await.unwrap();
    assert_eq!(
        removed_zeta["removed"]["plugin_bytes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(gents_pack::plugin::store::read_record(home.path(), "zeta", "shared").is_err());
    assert!(
        gents_pack::plugin::store::read_bytes(home.path(), &digest_hex).is_err(),
        "last plugin referencing the shared bytes releases them"
    );
}

#[tokio::test]
async fn standalone_plugin_remove_releases_unreferenced_bytes() {
    let home = tempfile::tempdir().unwrap();
    let afb = build_shared_plugin(br#"{"standalone":true}"#);
    let digest_hex = {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(&afb))
    };
    let (mut plugin, _) = gents_pack::plugin::test_fixtures::build_plugin_pack(
        "orphan",
        &gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"standalone":true}"#),
        None,
    );
    plugin.name = "orphan".into();
    gents_pack::plugin::install::install_from_pack(
        home.path(),
        &gents_pack::plugin::install::OwningPack {
            namespace: "acme",
            coordinate: "acme/orphan",
            version: "1.0.0",
            digest: &format!("sha256:{}", "c".repeat(64)),
            gents_version: None,
        },
        gents_pack::plugin::install::ShippedPlugin {
            declaration: &plugin,
            artifact: &afb,
            instructions: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
        },
        false,
    )
    .unwrap();
    assert!(gents_pack::plugin::store::read_bytes(home.path(), &digest_hex).is_ok());

    let output = crate::request_helpers::capture_report(crate::commands::plugin::dispatch(
        crate::cli::PluginCommand::Remove(crate::cli::PluginRemoveArgs {
            name: "acme/orphan".into(),
            home: Some(home.path().to_path_buf()),
        }),
    ))
    .await
    .unwrap();
    assert_eq!(
        output["plugin_bytes"],
        json!([format!("sha256:{digest_hex}")])
    );
    assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "orphan").is_err());
    assert!(gents_pack::plugin::store::read_bytes(home.path(), &digest_hex).is_err());
}

#[tokio::test]
async fn documents_pack_removal_releases_materialized_asset_cache() {
    let home = initialized_home().await;
    let pack = documents_pack_dir();
    std::fs::create_dir_all(pack.path().join("templates")).unwrap();
    std::fs::write(pack.path().join("templates/hello.txt"), "hello").unwrap();
    let manifest_path = pack.path().join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["assets"]
        .as_array_mut()
        .unwrap()
        .push(json!("templates/hello.txt"));
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    install(home.path(), pack.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let record = gents_pack::pack::read_home_install(home.path(), "gents/demo_pack")
        .unwrap()
        .expect("documents pack home record");
    assert!(
        !record.assets.is_empty(),
        "asset class should be materialized"
    );
    let cache_dir = home.path().join(&record.assets);
    assert!(cache_dir.is_dir(), "cache dir exists before removal");

    let removed = remove_pkg(home.path(), "gents/demo_pack").await.unwrap();
    assert_eq!(removed["removed"]["assets"], json!([record.assets]));
    assert!(
        !cache_dir.exists(),
        "materialized asset cache must be released"
    );
}

fn documents_pack_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1, "name": "demo_pack", "version": "1.0.0",
            "description": "A minimal document pack", "authors": ["tests"], "tags": [],
            "kind": "documents", "assets": ["README.md", "pack_config.json"],
            "dependencies": [], "config": "pack_config.json",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# demo_pack").unwrap();
    std::fs::write(
        dir.path().join("pack_config.json"),
        serde_json::to_vec(&json!({
            "node": { "node_did": "${GENTS_PACK_NODE_DID}" },
            "tools": [{ "tools_id": "demo-tools", "display_name": "No tools" }],
        }))
        .unwrap(),
    )
    .unwrap();
    dir
}

async fn initialized_home() -> tempfile::TempDir {
    use clap::Parser;
    let home = tempfile::tempdir().unwrap();
    let cli = crate::cli::Cli::try_parse_from([
        "gents",
        "init",
        "--store-key-custody",
        "file",
        "--node-name",
        "installer",
        "--home",
        home.path().to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::cli::Command::Init(init_args)) = cli.command else {
        panic!("expected init")
    };
    crate::commands::init::init(init_args).await.unwrap();
    home
}

async fn demo_tools_rows(home: &Path) -> usize {
    let (access, _) = crate::resolve_config_access(Some(home), None)
        .await
        .unwrap();
    let response = access
        .execute(r#"{ Tools(filter: {tools_id: {_eq: "demo-tools"}}) { _docID } }"#)
        .await
        .unwrap();
    let count = response["data"]["Tools"].as_array().unwrap().len();
    if let Some(node) = access.local_node() {
        node.shutdown().await.expect("node shutdown");
    }
    count
}

#[tokio::test]
async fn failed_document_removal_releases_its_node_before_the_next_command() {
    let home = initialized_home().await;
    let error = remove_pkg(home.path(), "gents/missing").await.unwrap_err();
    assert!(format!("{error:#}").contains("gents/missing is not installed"));
    assert_eq!(demo_tools_rows(home.path()).await, 0);
}

#[tokio::test]
async fn documents_pack_with_a_home_record_is_removed_from_the_node_and_forgotten() {
    let home = initialized_home().await;
    let pack = documents_pack_dir();
    install(home.path(), pack.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let record = gents_pack::pack::read_home_install(home.path(), "gents/demo_pack")
        .unwrap()
        .expect("a documents install records itself in the home");
    assert_eq!(record.kind, gents_pack::pack::PackKind::Documents);
    assert_eq!(demo_tools_rows(home.path()).await, 1);

    remove_pkg(home.path(), "gents/demo_pack").await.unwrap();

    assert_eq!(
        demo_tools_rows(home.path()).await,
        0,
        "the pack's documents leave the node"
    );
    assert!(
        gents_pack::pack::read_home_install(home.path(), "gents/demo_pack")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn assets_pack_still_takes_the_early_path() {
    let home = tempfile::tempdir().unwrap();
    install(home.path(), assets_fixture_spec()).await.unwrap();
    let record = gents_pack::pack::read_home_install(home.path(), "fixture/assets_fixture")
        .unwrap()
        .unwrap();
    assert_eq!(record.kind, gents_pack::pack::PackKind::Assets);

    remove_pkg(home.path(), "fixture/assets_fixture")
        .await
        .unwrap();

    assert!(!home.path().join("data").exists(), "no node was opened");
    assert!(
        gents_pack::pack::read_home_install(home.path(), "fixture/assets_fixture")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn referenced_plugin_removal_refuses_before_changing_pack_or_store_records() {
    let afb = build_shared_plugin(b"{}");
    for documents in [true, false] {
        let home = initialized_home().await;
        let pack = plugin_pack_dir("acme", "tools", "shared", &afb);
        if documents {
            let path = pack.path().join("manifest.json");
            let mut manifest: Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            manifest["kind"] = json!("documents");
            manifest["config"] = json!("pack_config.json");
            manifest["assets"]
                .as_array_mut()
                .unwrap()
                .push(json!("pack_config.json"));
            std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            std::fs::write(
                pack.path().join("pack_config.json"),
                serde_json::to_vec(&json!({
                    "node": {"node_did": "${GENTS_PACK_NODE_DID}"},
                    "tools": [{"tools_id": "owned-tools"}],
                }))
                .unwrap(),
            )
            .unwrap();
        }
        install(home.path(), pack.path().to_str().unwrap().to_owned())
            .await
            .unwrap();
        let (access, owner) = super::super::resolve_scope_owner(&scope(home.path()))
            .await
            .unwrap();
        let mut request = gents_pack::pack::plugin_wire::WireRequest {
            plugin: "acme/shared".into(),
            agent: selected_agent(&access, &owner).await,
            targets_from: Vec::new(),
            remove: false,
            preview: false,
            tool_calls_consent: false,
        };
        gents_pack::pack::plugin_wire::wire_in(
            &access,
            &owner,
            home.path(),
            &request,
            gents_host::http::pack_wire_client::SIGNERS,
        )
        .await
        .unwrap();
        access
            .local_node()
            .unwrap()
            .shutdown()
            .await
            .expect("node shutdown");
        drop(access);
        if !documents {
            let error = crate::request_helpers::capture_report(crate::commands::plugin::dispatch(
                crate::cli::PluginCommand::Remove(crate::cli::PluginRemoveArgs {
                    name: "acme/shared".into(),
                    home: Some(home.path().to_path_buf()),
                }),
            ))
            .await
            .unwrap_err();
            assert!(format!("{error:#}").contains("acme/shared"));
        }
        let before = gents_pack::pack::read_home_install(home.path(), "acme/tools").unwrap();
        let plugin = gents_pack::plugin::store::read_record(home.path(), "acme", "shared").unwrap();
        let error = remove_pkg(home.path(), "acme/tools").await.unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("acme/shared") && error.contains("--remove"),
            "{error}"
        );
        assert_eq!(
            gents_pack::pack::read_home_install(home.path(), "acme/tools").unwrap(),
            before
        );
        assert_eq!(
            gents_pack::plugin::store::read_record(home.path(), "acme", "shared").unwrap(),
            plugin
        );
        let (access, owner) = super::super::resolve_scope_owner(&scope(home.path()))
            .await
            .unwrap();
        request.remove = true;
        gents_pack::pack::plugin_wire::wire_in(
            &access,
            &owner,
            home.path(),
            &request,
            gents_host::http::pack_wire_client::SIGNERS,
        )
        .await
        .unwrap();
        access
            .local_node()
            .unwrap()
            .shutdown()
            .await
            .expect("node shutdown");
        drop(access);
        // Once nothing selects the plugin, the removal retires it.
        remove_pkg(home.path(), "acme/tools").await.unwrap();
        assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "shared").is_err());
    }
}

fn build_shared_plugin(output: &[u8]) -> Vec<u8> {
    gents_pack::plugin::test_fixtures::build_plugin_afb(
        &gents_pack::plugin::test_fixtures::constant_output_wat(output),
    )
}

#[tokio::test]
async fn wiring_holds_store_lock_through_pin_commit() {
    let old = build_shared_plugin(br#"{"v":"old"}"#);
    let new = build_shared_plugin(br#"{"v":"new"}"#);
    for case in
        gents_lean_vocab::families::contracts_pack_installation_wire_lock_install_during_wire::cases(
        )
    {
        let home = initialized_home().await;
        let original = plugin_pack_dir("acme", "tools", "shared", &old);
        let replacement = plugin_pack_dir("acme", "tools", "shared", &new);
        install(home.path(), original.path().to_str().unwrap().to_owned())
            .await
            .unwrap();
        let (access, owner) = super::super::resolve_scope_owner(&scope(home.path()))
            .await
            .unwrap();
        let expected_digest = gents_pack::plugin::store::read_record(home.path(), "acme", "shared")
            .unwrap()
            .digest;
        let pause = std::sync::Arc::new(gents_pack::pack::plugin_wire::WireTestPause {
            home: home.path().to_owned(),
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let writer = case.input.held.then(|| {
            *gents_pack::pack::plugin_wire::WIRE_TEST_PAUSE
                .lock()
                .unwrap() = Some(pause.clone());
            tokio::spawn({
                let access = access.clone();
                let owner = owner.clone();
                let path = home.path().to_owned();
                async move {
                    let request = gents_pack::pack::plugin_wire::WireRequest {
                        plugin: "acme/shared".into(),
                        agent: selected_agent(&access, &owner).await,
                        targets_from: Vec::new(),
                        remove: false,
                        preview: false,
                        tool_calls_consent: false,
                    };
                    gents_pack::pack::plugin_wire::wire_in(
                        &access,
                        &owner,
                        &path,
                        &request,
                        gents_host::http::pack_wire_client::SIGNERS,
                    )
                    .await
                }
            })
        });
        if writer.is_some() {
            pause.reached.notified().await;
        }
        let (archive_bytes, _) = gents_pack::pack::archive::pack_dir(replacement.path()).unwrap();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&archive_bytes).unwrap();
        let notify_access = access.clone();
        let notify_owner = owner.clone();
        let notify_home = home.path().to_owned();
        let result = gents_pack::pack::plugin_lifecycle::install_with_lease_wait(
            home.path(),
            &archive,
            false,
            gents_pack::pack::plugin_lifecycle::PluginSlotBindings {
                owner: Some(&owner),
                bindings: &std::collections::BTreeMap::new(),
            },
            gents_pack::pack::plugin_lifecycle::PluginInstallOrigin {
                installed_via: gents_pack::pack::InstalledVia::Operator,
                source: gents_pack::pack::PackSource::Local { file_name: None },
                lease_wait: std::time::Duration::from_millis(200),
            },
            move |identity, _| async move {
                gents_pack::pack::record_plugin_store_change(
                    &notify_access,
                    &notify_owner,
                    &notify_home,
                    &identity.coordinate,
                    Some(&identity),
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            },
        )
        .await;
        case.check(
        gents_lean_vocab::families::contracts_pack_installation_wire_lock_install_during_wire::WireLockPublish {
            publish_allowed: result.is_ok(),
        },
    );
        let Some(writer) = writer else {
            access
                .local_node()
                .unwrap()
                .shutdown()
                .await
                .expect("node shutdown");
            continue;
        };
        assert!(format!("{:#}", result.unwrap_err()).contains("plugin store is busy"));
        pause.release.notify_one();
        writer.await.unwrap().unwrap();
        *gents_pack::pack::plugin_wire::WIRE_TEST_PAUSE
            .lock()
            .unwrap() = None;
        let agent = selected_agent(&access, &owner).await;
        let (_, tools) = access
            .transact_write("test.wire.pin", |txn| {
                let owner = &owner;
                let agent = &agent;
                Box::pin(async move {
                    gents_documents::load_agent_context_and_tools_in_txn(txn, owner, agent).await
                })
            })
            .await
            .unwrap();
        let tools = tools.unwrap();
        let pin = tools
            .integrations
            .unwrap()
            .plugins
            .unwrap()
            .into_iter()
            .find(|entry| entry.plugin == "acme/shared")
            .unwrap()
            .digest;
        assert_eq!(pin.as_deref(), Some(expected_digest.as_str()));
        access
            .local_node()
            .unwrap()
            .shutdown()
            .await
            .expect("node shutdown");
    }
}

#[tokio::test]
async fn documents_pack_with_schema_patch_installs_after_schema_application() {
    let home = initialized_home().await;
    let afb = build_shared_plugin(b"{}");
    let pack = plugin_pack_dir("acme", "schema_patch", "shared", &afb);
    let manifest_path = pack.path().join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["kind"] = json!("documents");
    manifest["config"] = json!("pack_config.json");
    manifest["assets"].as_array_mut().unwrap().extend([
        json!("pack_config.json"),
        json!("schemas/patch_probe.graphql"),
        json!("schemas/patch_probe.patch.json"),
    ]);
    std::fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    std::fs::write(
        pack.path().join("pack_config.json"),
        serde_json::to_vec(&json!({
            "node": {"node_did": "${GENTS_PACK_NODE_DID}"},
            "tools": [{"tools_id": "patch-fixture-tools"}]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::create_dir_all(pack.path().join("schemas")).unwrap();
    std::fs::write(
        pack.path().join("schemas/patch_probe.graphql"),
        "type PackPatchProbe { original: String }",
    )
    .unwrap();
    std::fs::write(pack.path().join("schemas/patch_probe.patch.json"), serde_json::to_vec(&json!([
        {"op":"add", "path":"/PackPatchProbe/Fields/-", "value":{"Name":"added", "Kind":"String"}}
    ])).unwrap()).unwrap();
    install(home.path(), pack.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let (access, _) = super::super::resolve_scope_owner(&scope(home.path()))
        .await
        .unwrap();
    let response = access
        .execute("{ PackPatchProbe { added } }")
        .await
        .unwrap();
    assert_eq!(response["data"]["PackPatchProbe"], json!([]));
    let tools = access
        .execute("{ Tools(filter: {tools_id: {_eq: \"patch-fixture-tools\"}}) { tools_id } }")
        .await
        .unwrap();
    assert_eq!(tools["data"]["Tools"].as_array().unwrap().len(), 1);
    access
        .local_node()
        .unwrap()
        .shutdown()
        .await
        .expect("node shutdown");
}

#[tokio::test]
async fn remote_wire_refuses_new_pin_before_http_access_but_allows_preview_and_remove() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let calls = calls.clone();
        move || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    let access = gents_store::config_client::ConfigAccess::graphql(format!(
        "http://{address}/api/v0/graphql"
    ));
    for (preview, remove) in [(false, false), (true, false), (false, true)] {
        let request = gents_pack::pack::plugin_wire::WireRequest {
            plugin: "acme/missing".into(),
            agent: "engineer".into(),
            targets_from: vec![],
            remove,
            preview,
            tool_calls_consent: false,
        };
        let error = gents_pack::pack::plugin_wire::wire_in_spawned(
            &access,
            "did:key:remote",
            home.path(),
            &request,
            gents_pack::pack::plugin_wire::HeldUser::Load(
                gents_service::home_state::load_held_user_identity,
            ),
        )
        .await
        .unwrap_err();
        let text = format!("{error:#}");
        let allowed = gents_pack::pack::plugin_wire::wire_target_allowed(false, preview, remove);
        assert_eq!(
            text.contains("cannot publish a plugin pin through GraphQL"),
            !allowed,
            "{text}"
        );
        if !allowed {
            assert!(
                text.contains("stop the runtime")
                    && text.contains("--home <node-home>")
                    && text.contains("without --graphql"),
                "{text}"
            );
        } else {
            assert!(text.contains("not installed"), "{text}");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn wire_through_a_served_endpoint_reads_its_plan_before_reaching_the_runtime() {
    let home = initialized_home().await;
    let init = gents_service::home_state::read_init_config(home.path())
        .unwrap()
        .unwrap();
    let (local, owner) = super::super::resolve_scope_owner(&scope(home.path()))
        .await
        .unwrap();
    let agent_did = selected_agent(&local, &owner).await;
    if let Some(node) = local.local_node() {
        node.shutdown().await.expect("node shutdown");
    }
    let url = "http://127.0.0.1:56789/api/v0/graphql";
    gents_service::home_state::write_runtime_state(
        home.path(),
        &gents_service::state::StoredRuntimeState {
            home: home.path().to_string_lossy().into_owned(),
            graphql: url.into(),
            node_name: init.node_name.clone(),
            node_did: init.node_did.clone(),
            default_agent_did: agent_did,
            p2p_transport: "pinc".into(),
            p2p_peer_id: None,
            p2p_listen_addresses: vec![],
            p2p_admission: None,
        },
    )
    .unwrap();
    let access = gents_store::config_client::ConfigAccess::graphql(url);
    let request = gents_pack::pack::plugin_wire::WireRequest {
        plugin: "acme/missing".into(),
        agent: "engineer".into(),
        targets_from: vec![],
        remove: false,
        preview: false,
        tool_calls_consent: false,
    };
    let error = gents_pack::pack::plugin_wire::wire_in(
        &access,
        &init.node_did,
        home.path(),
        &request,
        gents_host::http::pack_wire_client::SIGNERS,
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("acme/missing is not installed"));
}

#[tokio::test]
async fn removal_holds_plugin_lock_after_reference_check_until_deletion() {
    for case in
        gents_lean_vocab::families::contracts_pack_installation_wire_lock_wire_during_removal::cases(
        )
    {
        let home = initialized_home().await;
        let afb = build_shared_plugin(b"{}");
        let pack = plugin_pack_dir("acme", "tools", "shared", &afb);
        install(home.path(), pack.path().to_str().unwrap().to_owned())
            .await
            .unwrap();
        let pause = std::sync::Arc::new(super::RemovalTestPause {
            home: home.path().to_owned(),
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let remover = case.input.held.then(|| {
            *super::REMOVAL_TEST_PAUSE.lock().unwrap() = Some(pause.clone());
            tokio::spawn({
                let home = home.path().to_owned();
                async move { super::remove_home_install(&home, "acme/tools").await }
            })
        });
        if remover.is_some() {
            pause.reached.notified().await;
        }
        // A wire while the removal holds the plugin store lock is refused, whether
        // at the offline open that reads installed plugins or at the pin publish.
        let result = async {
            let (access, owner) = super::super::resolve_scope_owner(&scope(home.path())).await?;
            let request = gents_pack::pack::plugin_wire::WireRequest {
                plugin: "acme/shared".into(),
                agent: selected_agent(&access, &owner).await,
                targets_from: vec![],
                remove: false,
                preview: false,
                tool_calls_consent: false,
            };
            let wired = gents_pack::pack::plugin_wire::wire_in(
                &access,
                &owner,
                home.path(),
                &request,
                gents_host::http::pack_wire_client::SIGNERS,
            )
            .await;
            access
                .local_node()
                .unwrap()
                .shutdown()
                .await
                .expect("node shutdown");
            wired
        }
        .await;
        case.check(
        gents_lean_vocab::families::contracts_pack_installation_wire_lock_wire_during_removal::WireLockPublish {
            publish_allowed: result.is_ok(),
        },
    );
        let Some(remover) = remover else {
            continue;
        };
        assert!(format!("{:#}", result.unwrap_err()).contains("plugin store is busy"));
        pause.release.notify_one();
        remover.await.unwrap().unwrap();
        *super::REMOVAL_TEST_PAUSE.lock().unwrap() = None;
        assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "shared").is_err());
    }
}

#[tokio::test]
async fn delegated_home_removal_uses_the_existing_store_guard() {
    let home = initialized_home().await;
    let afb = build_shared_plugin(b"{}");
    let pack = plugin_pack_dir("acme", "tools", "shared", &afb);
    install(home.path(), pack.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let guard = gents_pack::plugin::store::try_lock_store(home.path()).unwrap();
    super::remove_home_install_with_guard(home.path(), "acme/tools", guard)
        .await
        .unwrap();
    assert!(gents_pack::plugin::store::read_record(home.path(), "acme", "shared").is_err());
}

/// A wire batch is one transaction: a pair refused after another was planned
/// leaves the earlier pair unwritten, where one write per pair left it wired.
#[tokio::test]
async fn a_refused_pair_leaves_every_pair_of_its_batch_unwritten() {
    let afb = build_shared_plugin(b"{}");
    let home = initialized_home().await;
    let pack = plugin_pack_dir("acme", "tools", "shared", &afb);
    install(home.path(), pack.path().to_str().unwrap().to_owned())
        .await
        .unwrap();
    let (access, owner) = super::super::resolve_scope_owner(&scope(home.path()))
        .await
        .unwrap();
    let agent = selected_agent(&access, &owner).await;
    let tools = || {
        access.transact_readonly("test.batch_tools", |txn| {
            let (owner, agent) = (&owner, &agent);
            Box::pin(async move {
                Ok::<_, anyhow::Error>(serde_json::to_value(
                    gents_documents::load_agent_context_and_tools_in_txn(txn, owner, agent).await?,
                )?)
            })
        })
    };
    let before = tools().await.unwrap();
    let wire = |agent: &str, preview: bool| gents_pack::pack::plugin_wire::ClientWire {
        request: gents_pack::pack::plugin_wire::WireRequest {
            plugin: "acme/shared".into(),
            agent: agent.to_owned(),
            targets_from: Vec::new(),
            remove: false,
            preview,
            tool_calls_consent: false,
        },
        plan: None,
    };
    let refused = gents_pack::pack::plugin_wire::wire_batch_in(
        &access,
        &owner,
        home.path(),
        vec![wire(&agent, false), wire("did:key:zNoSuchAgent", false)],
        gents_host::http::pack_wire_client::SIGNERS,
    )
    .await
    .expect_err("an agent without Tools refuses the batch");
    assert!(
        format!("{refused:#}").contains("did:key:zNoSuchAgent"),
        "{refused:#}"
    );
    assert_eq!(tools().await.unwrap(), before, "the first pair was written");

    let mixed = gents_pack::pack::plugin_wire::wire_batch_in(
        &access,
        &owner,
        home.path(),
        vec![wire(&agent, true), wire(&agent, false)],
        gents_host::http::pack_wire_client::SIGNERS,
    )
    .await
    .expect_err("a batch previews or writes every pair alike");
    assert!(
        mixed
            .downcast_ref::<gents_pack::pack::plugin_wire::MixedWireBatch>()
            .is_some(),
        "{mixed:#}"
    );
    assert_eq!(tools().await.unwrap(), before);

    let wired = gents_pack::pack::plugin_wire::wire_batch_in(
        &access,
        &owner,
        home.path(),
        vec![wire(&agent, false)],
        gents_host::http::pack_wire_client::SIGNERS,
    )
    .await
    .unwrap();
    assert_eq!(wired.len(), 1);
    assert_ne!(tools().await.unwrap(), before);
    access
        .local_node()
        .unwrap()
        .shutdown()
        .await
        .expect("node shutdown");
}
