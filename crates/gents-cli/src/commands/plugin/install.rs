use anyhow::{Context, Result};
use serde_json::json;

use crate::cli::args::PluginInstallArgs;
use crate::commands::pack::registry::{fetch_pack, resolve_registry_url_for_home, RegistryClient};

pub(crate) async fn install(args: PluginInstallArgs) -> Result<()> {
    let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(&args.name);
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let base_url = resolve_registry_url_for_home(args.registry.as_deref(), Some(&home));
    let client = RegistryClient::new(base_url.clone());

    let pack = fetch_pack(
        &client,
        Some(&home),
        namespace,
        name,
        args.version.as_deref(),
    )
    .await
    .with_context(|| format!("fetching {namespace}/{name} from {base_url}"))?;
    let manifest = pack.archive.manifest();
    anyhow::ensure!(
        !manifest.metadata.plugins.is_empty(),
        "{namespace}/{name} carries no plugins; install the whole pack with gents config pack install"
    );
    let source = gents_pack::pack::PackSource::Registry {
        namespace: pack.namespace.clone(),
        name: pack.name.clone(),
        version: pack.version.clone(),
        artifact_digest: pack.artifact_digest.clone(),
    };
    let notification_scope = crate::commands::pack::plugin_notification_scope(&home).await?;
    if let Some((gents_store::config_client::ConfigAccess::Graphql(endpoint), owner)) =
        &notification_scope
    {
        use futures_util::StreamExt;
        let source = gents_pack::pack::resolved_pack::ResolvedPack::received(pack.archive, source)?;
        let dependencies =
            futures_util::stream::iter(source.manifest().metadata.dependencies.iter())
                .map(|coordinate| {
                    gents_pack::pack::resolved_pack::resolve_pack_source(
                        coordinate,
                        args.registry.as_deref(),
                        &home,
                    )
                })
                .buffered(4)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Result<Vec<_>>>()?;
        let pack_args = gents_pack::pack::install_flow::DocumentsInstallRequest {
            home: home.clone(),
            remote: false,
            inference_slots: Vec::new(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            force_rebind_concrete_did: false,
            edited: Default::default(),
            grant_authority: args.grant_authority,
            move_pin_tools: Vec::new(),
            wire: Vec::new(),
            environment: Default::default(),
        };
        crate::commands::pack::wire::record_approvals(
            &home,
            owner,
            std::iter::once(&source).chain(&dependencies),
            &[],
            &[],
        )
        .await?;
        let result = gents_host::http::pack_install_client::install_remote(
            endpoint,
            owner,
            &source,
            &dependencies,
            &pack_args,
            true,
        )
        .await
        .map_err(gents_pack::pack::PackChangeError::into_anyhow)?;
        return crate::print_json(&result);
    }
    let notify_scope = notification_scope.clone();
    let notify_home = home.clone();
    let result = gents_pack::pack::plugin_lifecycle::install_plugin(
        &home,
        &pack.archive,
        args.grant_authority,
        source,
        move |identity, changes| async move {
            if let Some((access, owner)) = notify_scope {
                gents_pack::pack::record_staged_plugin_store_change(
                    &access,
                    &owner,
                    gents_pack::pack::PluginStoreLocation {
                        home: &notify_home,
                        coordinate: &identity.coordinate,
                    },
                    Some(&identity),
                    &changes,
                    &[],
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            } else {
                Ok(())
            }
        },
    )
    .await;
    if let Some((access, _)) = &notification_scope {
        if let Some(node) = access.local_node() {
            if let Err(error) = node.shutdown().await {
                tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
            }
        }
    }
    let (record, installed) = result?;

    crate::print_json(&json!({
        "pack": format!("{namespace}/{name}"),
        "version": record.version,
        "plugins": installed,
        "home": home,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::pack::registry::tests::serve_fake_pack;
    use std::sync::atomic::Ordering;

    use super::super::store;

    fn echo_pack() -> (Vec<u8>, String) {
        let afb_bytes = crate::commands::plugin::testing::build_plugin_afb(
            "echo",
            b"fn main() { println!(\"ok\"); }",
        );
        let afb = afterburner_cloud::Afb::from_bytes(&afb_bytes).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (bytes, _) = super::super::plugin_pack(dir.path(), &afb, &afb_bytes).unwrap();
        let digest = {
            use sha2::Digest;
            format!("{:x}", sha2::Sha256::digest(&bytes))
        };
        (bytes, digest)
    }

    fn args(name: &str, registry: String, home: &std::path::Path) -> PluginInstallArgs {
        PluginInstallArgs {
            grant_authority: false,
            name: name.to_owned(),
            version: None,
            registry: Some(registry),
            home: Some(home.to_owned()),
        }
    }

    #[tokio::test]
    async fn a_published_plugin_installs_from_its_pack_and_runs_by_name() {
        let (bytes, digest) = echo_pack();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let (namespace, version) = (
            archive.manifest().metadata.namespace.clone(),
            archive.manifest().version.clone(),
        );
        let (base_url, state) = serve_fake_pack("echo", &version, bytes, digest).await;
        let home = tempfile::tempdir().unwrap();

        install(args(&format!("{namespace}/echo"), base_url, home.path()))
            .await
            .expect("install must succeed");

        assert_eq!(state.downloads.load(Ordering::SeqCst), 1);
        let record = store::read_record(home.path(), &namespace, "echo").expect("recorded");
        assert_eq!(record.version, version);
        assert_eq!(record.language, "rust");
        let hex = record.digest.strip_prefix("sha256:").unwrap();
        assert!(store::read_bytes(home.path(), hex).is_ok());
        assert_eq!(store::list_records(home.path()).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn install_and_remove_record_the_plugin_store_change_in_the_node() {
        use clap::Parser;
        let (bytes, digest) = echo_pack();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let (namespace, version) = (
            archive.manifest().metadata.namespace.clone(),
            archive.manifest().version.clone(),
        );
        let (base_url, _state) = serve_fake_pack("echo", &version, bytes, digest).await;
        let home = tempfile::tempdir().unwrap();
        let cli = crate::cli::Cli::try_parse_from([
            "gents",
            "init",
            "--store-key-custody",
            "file",
            "--node-name",
            "pluginner",
            "--home",
            home.path().to_str().unwrap(),
        ])
        .unwrap();
        let Some(crate::cli::Command::Init(init_args)) = cli.command else {
            panic!("expected init")
        };
        crate::commands::init::init(init_args).await.unwrap();
        let records = || async {
            let (access, _) = crate::resolve_config_access(Some(home.path()), None)
                .await
                .unwrap();
            let records = access.execute("{ PackInstallation { coordinate } }").await;
            access
                .local_node()
                .unwrap()
                .shutdown()
                .await
                .expect("node shutdown");
            records.unwrap()["data"]["PackInstallation"].clone()
        };

        install(args(&format!("{namespace}/echo"), base_url, home.path()))
            .await
            .unwrap();
        assert_eq!(
            records().await,
            serde_json::json!([{ "coordinate": format!("{namespace}/echo") }])
        );
        // No Tools selects the plugin, so the removal retires it: the
        // store record goes and the Node releases its record.
        super::super::remove(crate::cli::args::PluginRemoveArgs {
            name: format!("{namespace}/echo"),
            home: Some(home.path().to_owned()),
        })
        .await
        .unwrap();
        assert!(store::read_record(home.path(), &namespace, "echo").is_err());
        assert_eq!(records().await, serde_json::json!([]));
    }

    #[tokio::test]
    async fn plugin_install_writes_an_operator_home_record() {
        let (bytes, digest) = echo_pack();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let (namespace, version) = (
            archive.manifest().metadata.namespace.clone(),
            archive.manifest().version.clone(),
        );
        let (base_url, _state) = serve_fake_pack("echo", &version, bytes, digest).await;
        let home = tempfile::tempdir().unwrap();

        install(args(&format!("{namespace}/echo"), base_url, home.path()))
            .await
            .unwrap();

        let record = gents_pack::pack::read_home_install(home.path(), &format!("{namespace}/echo"))
            .unwrap()
            .expect("a plugin install records itself in the home");
        assert_eq!(record.kind, gents_pack::pack::PackKind::Plugins);
        assert_eq!(record.version, version);
        assert_eq!(record.plugins.len(), 1);
        assert_eq!(
            record.installed_via,
            Some(gents_pack::pack::InstalledVia::Operator)
        );
    }

    #[tokio::test]
    async fn a_digest_mismatch_is_refused_and_nothing_is_installed() {
        let (bytes, _) = echo_pack();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let namespace = archive.manifest().metadata.namespace.clone();
        let version = archive.manifest().version.clone();
        let (base_url, _) = serve_fake_pack("echo", &version, bytes, "0".repeat(64)).await;
        let home = tempfile::tempdir().unwrap();

        let error = install(args(&format!("{namespace}/echo"), base_url, home.path()))
            .await
            .expect_err("a digest mismatch must be refused");
        assert!(format!("{error:#}").contains(&"0".repeat(64)), "{error:#}");
        assert!(store::list_records(home.path()).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_pack_from_another_namespace_is_refused() {
        let (bytes, digest) = echo_pack();
        let version = gents_pack::pack::archive::PackArchive::from_bytes(&bytes)
            .unwrap()
            .manifest()
            .version
            .clone();
        let (base_url, _) = serve_fake_pack("echo", &version, bytes, digest).await;
        let home = tempfile::tempdir().unwrap();

        let error = install(args("someone_else/echo", base_url, home.path()))
            .await
            .expect_err("an artifact from another namespace must be refused");
        assert!(
            format!("{error:#}").contains("different identity"),
            "{error:#}"
        );
        assert!(store::list_records(home.path()).unwrap().is_empty());
    }

    #[test]
    fn a_plugin_is_published_as_a_single_plugin_pack() {
        let (bytes, _) = echo_pack();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let manifest = archive.manifest();
        assert_eq!(manifest.name, "echo");
        assert_eq!(manifest.metadata.kind, gents_pack::pack::PackKind::Plugins);
        assert_eq!(manifest.metadata.plugins.len(), 1);
        assert_eq!(manifest.metadata.plugins[0].artifact, "plugins/echo.afb");
        assert!(archive.plugin_artifact("echo").is_ok());
        assert!(archive.asset("README.md").is_ok());
    }
}

#[cfg(test)]
mod instruction_tests {
    use crate::commands::plugin::store;

    #[tokio::test]
    async fn a_plugins_tool_markdown_is_what_the_model_sees() {
        let afb = crate::commands::plugin::testing::build_plugin_afb(
            "echo",
            b"fn main() { println!(\"{{}}\"); }",
        );
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tools");
        std::fs::create_dir_all(root.join("plugins/echo")).unwrap();
        std::fs::write(root.join("plugins/echo.afb"), &afb).unwrap();
        std::fs::write(root.join("README.md"), "# tools").unwrap();
        let markdown = "# echo\n\nReturns its input unchanged.";
        std::fs::write(root.join("plugins/echo/TOOL.md"), markdown).unwrap();
        let language = afterburner_cloud::Afb::from_bytes(&afb)
            .unwrap()
            .manifest
            .package
            .language;
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&serde_json::json!({
                "manifest_version": 1, "name": "tools", "namespace": "team", "version": "1.0.0",
                "description": "Tools", "authors": ["team"], "tags": [], "kind": "plugins",
                "assets": ["README.md", "plugins/echo.afb", "plugins/echo/TOOL.md"],
                "plugins": [{"name": "echo", "description": "Echo tool.",
                             "artifact": "plugins/echo.afb", "language": language,
                             "input_schema": {"type": "object"},
                             "instructions": "plugins/echo/TOOL.md"}],
            }))
            .unwrap(),
        )
        .unwrap();
        let (bytes, _) = gents_pack::pack::archive::pack_dir(&root).unwrap();
        let archive = gents_pack::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        let home = tempfile::tempdir().unwrap();

        gents_pack::plugin::install::install_pack_plugins(
            home.path(),
            archive.manifest(),
            archive.digest(),
            |path| archive.asset(path),
            false,
        )
        .unwrap();

        let record = store::read_record(home.path(), "team", "echo").unwrap();
        assert_eq!(record.instructions.as_deref(), Some(markdown));
        let executor = std::sync::Arc::new(gents_toolcalls::plugin::executor::PluginExecutor::new(
            Some(home.path().to_owned()),
        ));
        let tool = gents_toolcalls::plugin::tool::PluginTool::resolve(
            executor,
            &gents_documents::PluginToolRef {
                tool_calls: false,
                plugin: "team/echo".into(),
                digest: None,
                input_fields: Vec::new(),
                job: None,
            },
            None,
        )
        .unwrap();
        let definition = gents_loop::tool::ToolDyn::definition(&tool, String::new()).await;
        assert_eq!(definition.description, markdown);
    }
}
