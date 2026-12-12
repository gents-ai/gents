pub(crate) use gents_client_ops::plugin_bind as bind;
mod build;
mod dirs;
mod install;
mod run;
pub(crate) use gents_pack::plugin::store;

use anyhow::{Context, Result};
use serde_json::json;

use crate::cli::args::{PluginCommand, PluginListArgs, PluginPublishArgs, PluginRemoveArgs};

pub(crate) async fn dispatch(command: PluginCommand) -> Result<()> {
    match command {
        PluginCommand::Build(args) => build::dispatch(args),
        PluginCommand::Publish(args) => publish(args).await,
        PluginCommand::Install(args) => install::install(args).await,
        PluginCommand::List(args) => list(args),
        PluginCommand::Remove(args) => remove(args).await,
        PluginCommand::Run(args) => run::run(args).await,
        PluginCommand::Bind(args) => bind::bind(args).await,
        PluginCommand::Unbind(args) => bind::unbind(args),
        PluginCommand::Dirs { command } => dirs::dispatch(command),
    }
}

async fn publish(args: PluginPublishArgs) -> Result<()> {
    let bytes =
        std::fs::read(&args.file).with_context(|| format!("reading {}", args.file.display()))?;
    anyhow::ensure!(!bytes.is_empty(), "{} is empty", args.file.display());
    let afb = afterburner_cloud::Afb::from_bytes(&bytes)
        .with_context(|| format!("{} is not a readable plugin .afb", args.file.display()))?;
    let dir = tempfile::tempdir().context("staging the plugin's pack")?;
    let (pack, header) = plugin_pack(dir.path(), &afb, &bytes)?;

    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let registry = crate::commands::pack::registry::resolve_registry_url_for_home(
        args.registry.as_deref(),
        Some(&home),
    );
    let token_flag =
        crate::commands::pack::registry::resolve_token_flag(args.token, args.token_stdin)?;
    let token = crate::commands::pack::account::resolve_publish_token(
        token_flag.as_deref(),
        &registry,
        &home,
    )?;
    let client = crate::commands::pack::registry::RegistryClient::new(registry);
    let response = client.publish(&token, pack).await?;

    crate::print_json(&json!({
        "pack": header.coordinate,
        "version": header.version,
        "digest": header.digest,
        "registry_response": response,
    }))
}

fn plugin_pack(
    dir: &std::path::Path,
    afb: &afterburner_cloud::Afb,
    bytes: &[u8],
) -> Result<(Vec<u8>, gents_pack::pack::archive::PackHeader)> {
    let package = &afb.manifest.package;
    anyhow::ensure!(
        gents_documents::pack_spec::is_valid_pack_name(&package.name)
            && gents_documents::pack_spec::is_valid_pack_name(&package.namespace),
        "{}/{} cannot be a pack: pack names are snake_case; rename the plugin",
        package.namespace,
        package.name
    );
    let declaration = declaration_from_artifact(afb)?;
    let artifact = declaration.artifact.clone();
    let description = declaration.description.clone();
    std::fs::create_dir_all(dir.join("plugins"))?;
    std::fs::write(dir.join(&artifact), bytes)?;
    std::fs::write(
        dir.join("README.md"),
        format!(
            "# {}\n\n{description}\n\nInstall with `gents config pack plugin install {}/{}`.\n",
            package.name, package.namespace, package.name
        ),
    )?;
    let manifest = json!({
        "manifest_version": 1,
        "name": package.name,
        "namespace": package.namespace,
        "version": package.version,
        "description": description,
        "authors": [package.namespace],
        "tags": package.keywords,
        "assets": ["README.md", artifact],
        "plugins": [declaration],
    });
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).context("encoding the plugin pack manifest")?,
    )?;
    gents_pack::pack::archive::pack_dir(dir)
}

fn list(args: PluginListArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let records = store::list_records(&home)?;
    crate::print_json(&json!({ "plugins": records }))
}

async fn remove(args: PluginRemoveArgs) -> Result<()> {
    let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(&args.name);
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let guard = store::StoreWriter::Offline(home.clone())
        .lock_until(nuclei::time::Instant::now() + store::LEASE_WAIT)
        .await?;
    // A pack's home record lists its plugins: release both through the pack
    // removal owner, never the plugin record alone.
    let owner = store::read_record(&home, namespace, name)
        .ok()
        .and_then(|record| record.owner_pack_coordinate);
    if let Some(coordinate) = owner {
        if let Some(record) = gents_pack::pack::read_home_install(&home, &coordinate)? {
            anyhow::ensure!(
                !record.has_documents && record.plugins.iter().all(|plugin| plugin.name == name),
                "{namespace}/{name} is installed by pack {coordinate} with other contents; remove it with gents config pack remove {coordinate}"
            );
            let removed =
                crate::commands::pack::remove_home_install_with_guard(&home, &coordinate, guard)
                    .await?;
            return crate::print_json(&json!({ "pack": coordinate, "removed": removed }));
        }
    }
    crate::commands::pack::ensure_home_plugins_unreferenced(
        &home,
        &std::collections::BTreeSet::from([format!("{namespace}/{name}")]),
        &guard,
    )
    .await?;
    let removed =
        store::remove_record_locked(&guard, &home, namespace, name).with_context(|| {
            format!(
                "{namespace}/{name} is not installed under {}",
                home.display()
            )
        })?;
    drop(guard);
    if let Some(coordinate) = &removed.owner_pack_coordinate {
        crate::commands::pack::warn_on_unrecorded_removal(
            coordinate,
            crate::commands::pack::record_plugin_retirement(&home, coordinate).await,
        );
    }
    let plugin_bytes = gents_pack::pack::home_removal::release_plugin_bytes(
        &store::StoreWriter::Offline(home.clone()),
        &std::collections::BTreeSet::from([removed.digest.clone()]),
    )
    .context(
        "the plugin record was removed, but unreferenced plugin-byte cleanup did not finish",
    )?;
    crate::print_json(&json!({ "removed": removed, "plugin_bytes": plugin_bytes }))
}

pub(crate) fn declaration_from_artifact(
    afb: &afterburner_cloud::Afb,
) -> Result<gents_pack::pack::PackPlugin> {
    let package = &afb.manifest.package;
    Ok(gents_pack::pack::PackPlugin {
        name: package.name.clone(),
        description: package
            .description
            .clone()
            .unwrap_or_else(|| format!("installed plugin {}/{}", package.namespace, package.name)),
        artifact: format!("plugins/{}.afb", package.name),
        source: None,
        language: package.language.clone(),
        input_schema: serde_json::json!({"type": "object"}),
        manifold: Some(serde_json::to_value(&afb.manifold).context("encoding plugin manifold")?),
        instructions: None,
        bind_dir: None,
        limits: None,
        model_slot: None,
        service: None,
        ..Default::default()
    })
}

#[cfg(test)]
pub(crate) mod testing {
    pub(crate) fn build_plugin_afb(name: &str, main_rs: &[u8]) -> Vec<u8> {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join(name);
        std::fs::create_dir_all(root.join("source")).expect("creating the source directory");
        std::fs::write(
            root.join("afb.toml"),
            format!(
                "[format]\nversion = \"1.0\"\n\n\
                 [package]\nname = \"{name}\"\nnamespace = \"gents\"\nversion = \"0.1.0\"\n\
                 language = \"rust\"\nentry = \"source/main.rs\"\n\n\
                 [runtime]\nmin = \"0.1.0\"\n"
            )
            .as_bytes(),
        )
        .expect("writing afb.toml");
        std::fs::write(
            root.join("manifold.json"),
            br#"{"fs":"None","net":"None","env":"None","crypto":false,"child_process":false}"#,
        )
        .expect("writing manifold.json");
        std::fs::write(
            root.join("Cargo.toml"),
            format!(
                "[workspace]\n\n\
                 [package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [[bin]]\nname = \"{name}\"\npath = \"source/main.rs\"\n"
            )
            .as_bytes(),
        )
        .expect("writing Cargo.toml");
        std::fs::write(root.join("source/main.rs"), main_rs).expect("writing source/main.rs");

        let owner = format!("test plugin ({name})");
        let local = crate::commands::afterburner_build::load_and_validate(&owner, &root)
            .unwrap_or_else(|error| panic!("loading the {name} package: {error:#}"));
        let out = dir.path().join(format!("{name}.afb"));
        let _guard = gents_client_ops::test_support::compile_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::commands::afterburner_build::compile(&owner, &root, local, &out)
            .unwrap_or_else(|error| panic!("compiling {name}: {error:#}"));
        std::fs::read(&out).expect("reading the compiled .afb")
    }

    pub(crate) fn build_echo_plugin() -> Vec<u8> {
        build_plugin_afb(
            "echo",
            b"use std::io::{Read, Write};\n\
              fn main() {\n\
              \x20\x20\x20\x20let mut buf = Vec::new();\n\
              \x20\x20\x20\x20if std::io::stdin().read_to_end(&mut buf).is_ok() {\n\
              \x20\x20\x20\x20\x20\x20\x20\x20let _ = std::io::stdout().write_all(&buf);\n\
              \x20\x20\x20\x20}\n\
              }\n",
        )
    }

    pub(crate) fn digest_of(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }

    pub(crate) fn build_bind_plugin_fixture() -> tempfile::TempDir {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../gents/tests/fixtures/packs/bind_plugin_fixture");
        let dir = tempfile::tempdir().expect("tempdir");
        copy_tree(&source, dir.path()).expect("copying the bind_plugin_fixture pack");
        let _guard = gents_client_ops::test_support::compile_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::commands::pack::build::build_pack(dir.path(), None)
            .expect("building the bind_plugin_fixture pack");
        dir
    }

    pub(crate) async fn hello_server() -> u16 {
        let app = axum::Router::new().route("/hello", axum::routing::get(|| async { "hello" }));
        let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
        server.detach();
        addr.port()
    }

    pub(crate) fn http_plugin_pack(port: u16) -> tempfile::TempDir {
        let afb = build_plugin_afb(
            "fetch",
            br##"use std::io::Read;
fn main() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    if input.contains("\"http_results\"") {
        println!("{{\"hello\":{}}}", input.contains("\"body\":\"hello\""));
    } else {
        let url = input.split("\"url\":\"").nth(1).and_then(|rest| rest.split('"').next());
        println!("{{\"http_calls\":{{\"requests\":[{{\"id\":\"a\",\"url\":\"{}\"}}]}}}}", url.unwrap_or_default());
    }
}
"##,
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let tests = dir.path().join("plugins/fetch/tests");
        std::fs::create_dir_all(&tests).unwrap();
        std::fs::write(dir.path().join("plugins/fetch.afb"), afb).unwrap();
        let manifest = serde_json::json!({
            "manifest_version": 1,
            "name": "http_plugin_fixture",
            "version": "0.1.0",
            "description": "A plugin that fetches through the host.",
            "namespace": "fixture",
            "authors": ["gents"],
            "tags": [],
            "assets": ["plugins/fetch.afb"],
            "plugins": [{
                "name": "fetch",
                "description": "Fetches a URL through the host.",
                "artifact": "plugins/fetch.afb",
                "source": "plugins/fetch",
                "language": "rust",
                "input_schema": {"type": "object"},
                "manifold": {
                    "fs": "None",
                    "net": {"OutboundHttp": [format!("http://127.0.0.1:{port}")]},
                    "env": "None",
                    "crypto": false,
                    "child_process": false
                }
            }]
        });
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        let case = serde_json::json!({
            "input": {"url": format!("http://127.0.0.1:{port}/hello")},
            "expect": {"hello": true}
        });
        std::fs::write(tests.join("hello.json"), case.to_string()).unwrap();
        dir
    }

    fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_tree(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::{PluginInstallArgs, PluginRunArgs};

    fn sample_plugin_afb() -> Vec<u8> {
        testing::build_plugin_afb("noop", b"fn main() { println!(\"{{}}\"); }")
    }

    #[nuclei::test]
    async fn install_list_run_remove_round_trip() {
        let afb_bytes = sample_plugin_afb();
        let afb = afterburner_cloud::Afb::from_bytes(&afb_bytes).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (pack, header) = plugin_pack(dir.path(), &afb, &afb_bytes).unwrap();
        let (base_url, _) = gents_client_ops::test_support::serve_fake_pack(
            "noop",
            &header.version,
            pack.clone(),
            testing::digest_of(&pack),
        )
        .await;
        let home = tempfile::tempdir().unwrap();
        let namespace = header.coordinate.split('/').next().unwrap().to_owned();

        install::install(PluginInstallArgs {
            grant_authority: false,
            name: format!("{namespace}/noop"),
            version: None,
            registry: Some(base_url),
            home: Some(home.path().to_owned()),
        })
        .await
        .expect("install must succeed");

        let records = store::list_records(home.path()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "noop");
        assert_eq!(
            records[0].digest,
            format!("sha256:{}", testing::digest_of(&afb_bytes))
        );

        run::run(PluginRunArgs {
            name: format!("{namespace}/noop"),
            input: None,
            home: Some(home.path().to_owned()),
            bind_dir: None,
        })
        .await
        .expect("running the just-installed plugin must succeed");

        store::remove_record(home.path(), &namespace, "noop").expect("remove");
        assert!(store::list_records(home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn standalone_plugin_remove_releases_unreferenced_bytes() {
        let home = tempfile::tempdir().unwrap();
        let afb = gents_pack::plugin::test_fixtures::build_plugin_afb(
            &gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"standalone":true}"#),
        );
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

        let output = crate::request_helpers::capture_report(dispatch(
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
}
