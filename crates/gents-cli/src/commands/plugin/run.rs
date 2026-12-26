use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_pack::plugin::model_binding::AccessModels;
use gents_pack::plugin::BoundDir;
use gents_plugin_exec::executor::PluginExecutor;

use crate::cli::args::PluginRunArgs;

use super::store::{self, InstalledPlugin};

#[derive(Debug, thiserror::Error)]
enum PluginRunLookupError {
    #[error("no plugins are installed in this home ({home}); plugin {coordinate} is not installed; install it with `gents config pack plugin install {coordinate}`")]
    NoPluginsInstalled {
        home: std::path::PathBuf,
        coordinate: String,
    },
}

fn installed_record(home: &Path, namespace: &str, name: &str) -> Result<InstalledPlugin> {
    let coordinate = format!("{namespace}/{name}");
    match PluginExecutor::new(Some(home.to_owned())).resolve(&coordinate, None) {
        Ok(record) => Ok(record),
        Err(error) if error.store_absent() == Some(store::StoreAbsent::Missing) => {
            Err(PluginRunLookupError::NoPluginsInstalled {
                home: home.to_owned(),
                coordinate,
            }
            .into())
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "{coordinate} is not installed or could not be read under {}; install it with `gents config pack plugin install {coordinate}`",
                home.display()
            )
        }),
    }
}

pub(crate) async fn run(args: PluginRunArgs) -> Result<()> {
    let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(&args.name);
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let record = installed_record(&home, namespace, name)?;
    let input = match &args.input {
        Some(raw) => serde_json::from_str::<serde_json::Value>(raw)
            .with_context(|| format!("--input is not valid JSON: {raw:?}"))?,
        None => serde_json::Value::Null,
    };
    let mut executor =
        PluginExecutor::new(Some(home.clone())).with_edge(gents_protocol::graphql::process_edge()?);
    if record.declaration.model_slot.is_some() && record.model_binding.is_some() {
        let (access, _) = crate::resolve_config_access(Some(&home), None).await?;
        executor = executor.with_models(Arc::new(AccessModels(access)));
    }
    let output = run_plugin(&executor, &record, input, args.bind_dir.as_deref()).await?;
    crate::print_json(&output)
}

async fn run_plugin(
    executor: &PluginExecutor,
    record: &InstalledPlugin,
    input: serde_json::Value,
    bind_dir: Option<&Path>,
) -> Result<serde_json::Value> {
    let coordinate = format!("{}/{}", record.namespace, record.name);
    let call = match bind_dir {
        Some(dir) => {
            let bound = BoundDir::new(dir, None)
                .with_context(|| format!("binding {} for {coordinate}", dir.display()))?;
            executor
                .call_bound(
                    record,
                    input,
                    bound,
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
        }
        None => {
            executor
                .call(
                    record,
                    input,
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
        }
    }
    .with_context(|| format!("calling plugin {coordinate}"))?;
    if let Some(note) = &call.binding_note {
        eprintln!("{note}");
    }
    call.outcome.into_output(&coordinate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_pack::plugin::PluginRunner;

    async fn run_installed(
        bytes: &[u8],
        record: &InstalledPlugin,
        input: serde_json::Value,
        bind_dir: Option<&Path>,
    ) -> Result<serde_json::Value> {
        let home = tempfile::tempdir().unwrap();
        let digest_hex = record.digest.strip_prefix("sha256:").unwrap();
        store::store_bytes(home.path(), digest_hex, bytes).unwrap();
        store::write_record(home.path(), record).unwrap();
        let executor = PluginExecutor::new(Some(home.path().to_owned()));
        run_plugin(&executor, record, input, bind_dir).await
    }

    fn build_echo_plugin() -> Vec<u8> {
        crate::commands::plugin::testing::build_echo_plugin()
    }

    fn sample_record(bytes: &[u8]) -> InstalledPlugin {
        InstalledPlugin {
            namespace: "gents".to_owned(),
            name: "echo".to_owned(),
            version: "0.1.0".to_owned(),
            digest: gents_protocol::digest::sha256_digest(bytes),
            language: "rust".to_owned(),
            granted: None,
            instructions: None,
            declaration: crate::commands::plugin::declaration_from_artifact(
                &afterburner_cloud::Afb::from_bytes(bytes).unwrap(),
            )
            .unwrap(),
            owner_pack_coordinate: None,
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        }
    }

    #[nuclei::test]
    async fn plugin_run_returns_the_plugins_own_output() {
        let bytes = build_echo_plugin();
        let input = serde_json::json!({"hello": "world", "n": 42});
        let output = run_installed(&bytes, &sample_record(&bytes), input.clone(), None)
            .await
            .expect("the echo plugin must run");
        assert_eq!(output, input);
    }

    #[nuclei::test]
    async fn plugin_run_over_graphql_refuses_only_runtime_native_models() -> Result<()> {
        use gents_documents::test_support::desired_state_fixtures::{
            apply, backend, config, document,
        };
        use gents_documents::test_support::SignedHome;
        use gents_pack::plugin::install::set_model_binding;
        use gents_protocol::operations::pack::ModelBinding;
        use gents_store::collection::Collection;
        use serde_json::json;

        let home = SignedHome::start("plugin-run", Default::default()).await;
        let mut documents = Vec::new();
        for wire in ["responses", "chat_completions"] {
            let mut server = backend(home.node_did(), wire);
            server["name"] = json!(wire);
            server["openai_wire_api"] = json!(wire);
            documents.push(document(server));
            documents.push(config(
                Collection::InferenceProfile,
                json!({
                    "node_did": home.node_did(), "profile_id": wire,
                    "backend_id": wire, "model_name": "model",
                }),
            ));
        }
        apply(&home.user_access, documents).await?;
        let (dir, mut record) = gents_pack::plugin::test_fixtures::installed_echo();
        record.declaration.model_slot = Some("optional".into());
        store::write_record(dir.path(), &record)?;
        let coordinate = format!("{}/{}", record.namespace, record.name);
        let binding = |profile_id: &str| ModelBinding {
            node_did: home.node_did().to_owned(),
            profile_id: profile_id.to_owned(),
        };
        let models = AccessModels(home.user_access.clone());
        let native = binding("responses");
        models.validate_binding(&native).await?;
        let record = set_model_binding(dir.path(), &coordinate, Some(native))?;
        let executor =
            PluginExecutor::new(Some(dir.path().to_owned())).with_models(Arc::new(models));
        let error = run_plugin(&executor, &record, json!({}), None)
            .await
            .expect_err("a native model cannot run over GraphQL");
        let message = format!("{error:#}");
        assert!(
            message.contains("runtime-only") && message.contains("agent tool"),
            "{message}"
        );
        assert!(!message.contains("plugin bind"), "{message}");

        for (profile, expected) in [
            ("chat_completions", json!({"model_calls": true})),
            ("missing", json!({})),
        ] {
            let record = set_model_binding(dir.path(), &coordinate, Some(binding(profile)))?;
            assert_eq!(
                run_plugin(&executor, &record, json!({}), None).await?,
                expected
            );
        }
        Ok(())
    }

    #[nuclei::test]
    async fn plugin_run_defaults_to_null_input() {
        let bytes = build_echo_plugin();
        let output = run_installed(
            &bytes,
            &sample_record(&bytes),
            serde_json::Value::Null,
            None,
        )
        .await
        .expect("must run");
        assert_eq!(output, serde_json::Value::Null);
    }

    #[nuclei::test]
    async fn installed_pack_retains_authored_admission_metadata() {
        let bytes = build_echo_plugin();
        let home = tempfile::tempdir().unwrap();
        let mut declaration = sample_record(&bytes).declaration;
        declaration.description = "Authored pack description".into();
        declaration.input_schema = serde_json::json!({
            "type": "object", "required": ["message"],
            "properties": {"message": {"type": "string"}},
        });
        declaration.manifold = None;
        gents_pack::plugin::install::install_from_pack(
            home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "team",
                coordinate: "team/echo",
                version: "1.0.0",
                digest: "sha256:test-pack-digest",
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &declaration,
                artifact: &bytes,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            false,
        )
        .unwrap();
        let record = store::read_record(home.path(), "team", "echo").unwrap();
        assert_eq!(record.declaration, declaration);
        let runner = PluginRunner::compile(&bytes, &record.declaration).unwrap();
        assert_eq!(runner.definition(), &declaration);
        assert_eq!(
            run_installed(&bytes, &record, serde_json::json!({"message": "ok"}), None)
                .await
                .unwrap(),
            serde_json::json!({"message": "ok"})
        );

        let mut invalid = record;
        invalid.declaration.manifold = Some(serde_json::json!({"fs": "invalid"}));
        assert!(
            run_installed(&bytes, &invalid, serde_json::Value::Null, None)
                .await
                .is_err()
        );
        let empty_home = tempfile::tempdir().unwrap();
        assert!(gents_pack::plugin::install::install_from_pack(
            empty_home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "team",
                coordinate: "team/echo",
                version: "1.0.0",
                digest: "sha256:test-pack-digest",
                gents_version: None
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &invalid.declaration,
                artifact: &bytes,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default()
            },
            false
        )
        .is_err());
        assert!(store::list_records(empty_home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn run_reads_the_installed_plugin_by_name_and_prints_its_output() {
        let bytes = build_echo_plugin();
        let home = tempfile::tempdir().unwrap();
        let record = sample_record(&bytes);
        let digest_hex = record.digest.strip_prefix("sha256:").unwrap();
        store::store_bytes(home.path(), digest_hex, &bytes).unwrap();
        store::write_record(home.path(), &record).unwrap();

        run(PluginRunArgs {
            name: "gents/echo".to_owned(),
            input: Some(r#"{"ok":true}"#.to_owned()),
            home: Some(home.path().to_owned()),
            bind_dir: None,
        })
        .await
        .expect("running an installed plugin by name must succeed");
    }

    #[nuclei::test]
    async fn running_a_plugin_that_is_not_installed_names_it() {
        let home = tempfile::tempdir().unwrap();
        store::bootstrap_store(home.path()).unwrap();
        let error = run(PluginRunArgs {
            name: "gents/does_not_exist".to_owned(),
            input: None,
            home: Some(home.path().to_owned()),
            bind_dir: None,
        })
        .await
        .expect_err("an uninstalled plugin must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("gents/does_not_exist"), "{message}");
        assert!(message.contains("not installed"), "{message}");
        assert!(
            message.contains(
                "install it with `gents config pack plugin install gents/does_not_exist`"
            ),
            "{message}"
        );
    }

    #[nuclei::test]
    async fn a_fresh_home_names_the_missing_plugin_once_and_creates_no_store() {
        let root = tempfile::tempdir().unwrap();
        for home in [root.path().to_owned(), root.path().join("nonexistent")] {
            let error = run(PluginRunArgs {
                name: "gents/missing".into(),
                input: None,
                home: Some(home.clone()),
                bind_dir: None,
            })
            .await
            .unwrap_err();
            assert_eq!(error.chain().count(), 1);
            let message = format!("{error:#}");
            assert_eq!(
                message
                    .matches("no plugins are installed in this home")
                    .count(),
                1
            );
            assert!(
                message
                    .contains("install it with `gents config pack plugin install gents/missing`"),
                "{message}"
            );
            assert!(!home
                .join(gents_store::local::home::PLUGINS_DIR_NAME)
                .exists());
        }
        assert!(!root.path().join("nonexistent").exists());
    }

    #[nuclei::test]
    async fn run_with_bind_dir_reads_only_the_bound_directory() {
        let fixture = crate::commands::plugin::testing::build_bind_plugin_fixture();
        let manifest: gents_pack::pack::PackManifest =
            serde_json::from_slice(&std::fs::read(fixture.path().join("manifest.json")).unwrap())
                .unwrap();
        let (archive_bytes, _) = gents_pack::pack::archive::pack_dir(fixture.path()).unwrap();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&archive_bytes).unwrap();
        let home = tempfile::tempdir().unwrap();
        gents_pack::plugin::install::install_pack_plugins(
            home.path(),
            &manifest,
            archive.digest(),
            |path| archive.asset(path),
            false,
        )
        .unwrap();
        let record = store::read_record(home.path(), "fixture", "list_files").unwrap();
        let digest_hex = record.digest.strip_prefix("sha256:").unwrap();
        let bytes = store::read_bytes(home.path(), digest_hex).unwrap();

        let listing = tempfile::tempdir().unwrap();
        std::fs::write(listing.path().join("one.txt"), b"1").unwrap();
        std::fs::write(listing.path().join("two.txt"), b"2").unwrap();

        let output = run_installed(
            &bytes,
            &record,
            serde_json::json!({"root": "unused"}),
            Some(listing.path()),
        )
        .await
        .expect("running bound to the listing directory must succeed");
        assert_eq!(output, serde_json::json!({"files": ["one.txt", "two.txt"]}));

        let real_root = serde_json::json!({"root": listing.path().to_str().unwrap()});
        let error = run_installed(&bytes, &record, real_root, None)
            .await
            .expect_err("without a binding the plugin has no filesystem access at all");
        assert!(
            format!("{error:#}").contains("trapped"),
            "expected a hard trap from the guest's own failed filesystem access: {error:#}"
        );
    }

    #[nuclei::test]
    async fn run_with_bind_dir_and_no_input_succeeds() {
        let fixture = crate::commands::plugin::testing::build_bind_plugin_fixture();
        let manifest: gents_pack::pack::PackManifest =
            serde_json::from_slice(&std::fs::read(fixture.path().join("manifest.json")).unwrap())
                .unwrap();
        let (archive_bytes, _) = gents_pack::pack::archive::pack_dir(fixture.path()).unwrap();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&archive_bytes).unwrap();
        let home = tempfile::tempdir().unwrap();
        gents_pack::plugin::install::install_pack_plugins(
            home.path(),
            &manifest,
            archive.digest(),
            |path| archive.asset(path),
            false,
        )
        .unwrap();

        let listing = tempfile::tempdir().unwrap();
        std::fs::write(listing.path().join("one.txt"), b"1").unwrap();

        run(PluginRunArgs {
            name: "fixture/list_files".to_owned(),
            input: None,
            home: Some(home.path().to_owned()),
            bind_dir: Some(listing.path().to_owned()),
        })
        .await
        .expect("a binding with no --input must supply the only field the plugin needs");
    }

    #[test]
    fn requested_authority_needs_consent_and_is_recorded() {
        let bytes = build_echo_plugin();
        let mut declaration = sample_record(&bytes).declaration;
        declaration.manifold = Some(serde_json::json!({
            "fs": "None", "net": {"OutboundHttp": ["api.example.com"]}, "env": "None",
            "crypto": false, "child_process": false
        }));
        let home = tempfile::tempdir().unwrap();
        let error = gents_pack::plugin::install::install_from_pack(
            home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "team",
                coordinate: "team/echo",
                version: "1.0.0",
                digest: "sha256:test-pack-digest",
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &declaration,
                artifact: &bytes,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            false,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("--grant-authority"),
            "{error:#}"
        );
        assert!(store::list_records(home.path()).unwrap().is_empty());

        let record = gents_pack::plugin::install::install_from_pack(
            home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "team",
                coordinate: "team/echo",
                version: "1.0.0",
                digest: "sha256:test-pack-digest",
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &declaration,
                artifact: &bytes,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            true,
        )
        .unwrap();
        assert!(record.granted.is_some());
        gents_pack::plugin::install::install_from_pack(
            home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "team",
                coordinate: "team/echo",
                version: "1.0.1",
                digest: "sha256:test-pack-digest-2",
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &declaration,
                artifact: &bytes,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            false,
        )
        .expect("the recorded grant covers the same request");
    }
}
