use anyhow::Result;
use gents_pack::pack::archive::OpenError;
use gents_pack::pack::core_packs::{self, PluginInterfaceError, Release, UpdateDecision};
use gents_pack::pack::registry::{advertised_release, open_candidate, CandidateError};
use gents_pack::pack::store::{list_pack_versions, PackStore, StoredName};
use gents_pack::pack::PackChangeError;
use gents_protocol::operations::pack::InstalledPack;
use serde_json::{json, Value};

use super::registry::{resolve_registry_url_for_home, RegistryClient};
use crate::args::{JsonOutputFormat, PackInstallArgs, PackOutdatedArgs, PackUpdateArgs, ScopeArgs};

pub async fn outdated_packs(scope: &ScopeArgs, registry: Option<&str>) -> Result<Vec<Value>> {
    let home = gents_service::home_state::resolve_home_dir(scope.home.as_deref());
    let node =
        if scope.graphql.is_some() || gents_store::local::home::init_config_path(&home).is_file() {
            Some(super::resolve_scope_owner(scope).await?)
        } else {
            None
        };
    let report = outdated_packs_on(
        scope.graphql.is_none().then_some(home.as_path()),
        node.as_ref()
            .map(|(access, owner)| (access, owner.as_str())),
        registry,
    )
    .await;
    // The next command, such as the install an update runs, reopens this store:
    // a dropped node's background tasks can still hold it.
    if let Some(node) = node.as_ref().and_then(|(access, _)| access.local_node()) {
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
    }
    report
}

pub async fn outdated_packs_on(
    home: Option<&std::path::Path>,
    node: Option<(&gents_store::config_client::ConfigAccess, &str)>,
    registry: Option<&str>,
) -> Result<Vec<Value>> {
    let installed = gents_pack::pack::installed_packs(home, node).await?;
    evaluate_outdated_packs(home, installed, registry).await
}

/// Evaluates registry freshness for locally installed packs merged with
/// pre-read node installations (e.g. read by a desktop client holding the
/// operator's User signing key).
pub async fn outdated_packs_with_installed(
    home: Option<&std::path::Path>,
    node_installed: Vec<gents_protocol::operations::pack::InstalledPack>,
    registry: Option<&str>,
) -> Result<Vec<Value>> {
    let mut packs = std::collections::BTreeMap::new();
    if let Some(home) = home {
        for pack in gents_pack::pack::installed_packs(Some(home), None).await? {
            packs.insert(pack.coordinate.clone(), pack);
        }
    }
    for pack in node_installed {
        packs.insert(pack.coordinate.clone(), pack);
    }
    evaluate_outdated_packs(home, packs.into_values().collect(), registry).await
}

async fn evaluate_outdated_packs(
    home: Option<&std::path::Path>,
    installed: Vec<gents_protocol::operations::pack::InstalledPack>,
    registry: Option<&str>,
) -> Result<Vec<Value>> {
    let client = RegistryClient::new(resolve_registry_url_for_home(registry, home));
    let runtime = core_packs::runtime_release();
    let store = home.map(HomeStore::read);
    let mut report = Vec::new();
    for pack in installed {
        let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(&pack.coordinate);
        let page = client.package(namespace, name).await;
        // The registry's page was read for the latest version; what it says
        // of the pack goes with it, so a list of packs asks once for each.
        let said = |field: &str| {
            page.as_ref()
                .ok()
                .and_then(|package| package[field].as_str())
                .map(str::to_owned)
        };
        let valid_link =
            |field: &str| said(field).filter(|link| gents_pack::pack::is_valid_pack_link(link));
        let (description, owner, repository, homepage) = (
            said("description"),
            said("owner"),
            valid_link("repository"),
            valid_link("homepage"),
        );
        let (latest, outdated, mut error) = match page {
            Err(error) => (None, None, Some(format!("{error:#}"))),
            Ok(package) => match package["latest"].as_str() {
                None => (
                    None,
                    None,
                    Some("the registry reported no latest version".to_owned()),
                ),
                Some(latest) => match is_newer(latest, &pack.version) {
                    Some(newer) => (Some(latest.to_owned()), Some(newer), None),
                    None => (
                        Some(latest.to_owned()),
                        None,
                        Some(format!(
                            "cannot compare registry version {latest} with installed {}: not semver",
                            pack.version
                        )),
                    ),
                },
            },
        };
        let mut entry = json!({
            "pack": pack.coordinate,
            "installed": pack.version,
            "digest": pack.digest,
            "source": pack.source,
            "latest": latest,
            "outdated": outdated,
            "description": description,
            "owner": owner,
            "repository": repository,
            "homepage": homepage,
        });
        let newer = match (&latest, outdated, &error) {
            (Some(latest), Some(true), None) => Some(latest.clone()),
            _ => None,
        };
        if let Some(latest) = newer {
            match built_for(&client, &pack.coordinate, &latest).await {
                Err(lookup) => error = Some(lookup),
                Ok(None) => {}
                Ok(Some(release)) => {
                    entry["gents_version"] = json!(release.to_string());
                    let refusal = PluginInterfaceError::refusal(
                        &pack.coordinate,
                        &latest,
                        &runtime,
                        Some(&release),
                    );
                    entry["loadable"] = json!(refusal.is_none());
                    if let Some(refusal) = refusal {
                        entry["reason"] = json!(refusal.to_string());
                    }
                }
            }
        }
        entry["error"] = json!(error);
        if let Some(store) = &store {
            store.describe(&pack, &mut entry);
        }
        report.push(entry);
    }
    Ok(report)
}

/// What a home's pack store holds, read once for a list of installed packs.
/// Only a local home has one: a remote node's store is out of reach, and its
/// packs are reported without these fields.
struct HomeStore {
    store: PackStore,
    /// Each coordinate's stored versions, newest first; `None` when the
    /// store's index could not be read.
    names: Option<std::collections::BTreeMap<String, Vec<StoredName>>>,
}

impl HomeStore {
    fn read(home: &std::path::Path) -> Self {
        let store = PackStore::new(home);
        let names = match store.names() {
            Ok(names) => Some(names.into_iter().collect()),
            Err(error) => {
                tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "failed to read the pack store's versions");
                None
            }
        };
        Self { store, names }
    }

    /// Adds what the store says of `pack` to its report entry: whether the
    /// installed archive is gone, and the versions stored beside it.
    fn describe(&self, pack: &InstalledPack, entry: &mut Value) {
        // A digest the store cannot name has no archive in it either.
        let present = self.store.contains(&pack.digest).unwrap_or(false);
        entry["archive_missing"] = json!(!present);
        if let Some(names) = &self.names {
            let stored = names
                .get(&pack.coordinate)
                .map(Vec::as_slice)
                .unwrap_or_default();
            stored_version_fields(stored, pack, entry);
        }
    }
}

/// The stored-version fields of an installed pack's report entry, named as
/// the node's own pack listing names them: `available_version` is the newest
/// stored version, and `other_stored_versions` are the stored archives other
/// than the installed one.
fn stored_version_fields(stored: &[StoredName], pack: &InstalledPack, entry: &mut Value) {
    let listing = list_pack_versions(
        stored,
        Some(StoredName {
            version: pack.version.clone(),
            digest: pack.digest.clone(),
        }),
    );
    entry["available_version"] = json!(stored.first().map(|newest| &newest.version));
    entry["other_stored_versions"] = listing
        .other_stored
        .iter()
        .map(|other| json!({ "version": other.version, "digest": other.digest }))
        .collect();
}

/// The release the registry says `coordinate` at `version` was built for;
/// `None` when it does not say.
async fn built_for(
    client: &RegistryClient,
    coordinate: &str,
    version: &str,
) -> Result<Option<Release>, String> {
    let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(coordinate);
    let entry = client
        .version(namespace, name, version)
        .await
        .map_err(|error| format!("{error:#}"))?;
    advertised_release(&entry).transpose().map_err(|error| {
        format!("the registry's gents_version for {coordinate} {version}: {error}")
    })
}

/// What the update does with `latest` of `pack` before installing it: keep
/// the installed version, with the refusal, when this runtime does not load
/// the candidate. The registry's `gents_version` decides without a download;
/// without it the candidate is downloaded and opened.
async fn keep_reason(
    client: &RegistryClient,
    pack: &Value,
    latest: &str,
) -> Option<PluginInterfaceError> {
    let coordinate = pack["pack"].as_str().unwrap_or_default();
    let refusal = match pack["gents_version"].as_str().map(Release::parse) {
        Some(Ok(release)) => PluginInterfaceError::refusal(
            coordinate,
            latest,
            &core_packs::runtime_release(),
            Some(&release),
        )?,
        Some(Err(_)) | None => {
            let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(coordinate);
            match open_candidate(client, namespace, name, latest).await {
                Err(CandidateError::Open(OpenError::Interface(refusal))) => refusal,
                _ => return None,
            }
        }
    };
    refusal
        .admission()
        .is_some_and(|admission| {
            core_packs::update_decision(admission) == UpdateDecision::KeepInstalled
        })
        .then_some(refusal)
}

fn is_newer(latest: &str, installed: &str) -> Option<bool> {
    let latest = semver::Version::parse(latest).ok()?;
    let installed = semver::Version::parse(installed).ok()?;
    Some(latest.cmp_precedence(&installed).is_gt())
}

fn select_packs<'a>(packs: &'a [Value], package: Option<&str>) -> Result<Vec<&'a Value>> {
    let selected: Vec<&Value> = packs
        .iter()
        .filter(|pack| {
            package.is_none_or(|package| {
                let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(package);
                pack["pack"] == format!("{namespace}/{name}").as_str()
            })
        })
        .collect();
    if let Some(package) = package {
        anyhow::ensure!(!selected.is_empty(), "{package} is not installed");
    }
    Ok(selected)
}

pub async fn outdated(args: PackOutdatedArgs) -> Result<()> {
    let packs = outdated_packs(&args.scope, args.registry.as_deref()).await?;
    let failed = packs.iter().any(|pack| !pack["error"].is_null());
    crate::report::print_json(&json!({ "packs": packs }))?;
    anyhow::ensure!(
        !failed,
        "the registry lookup failed for at least one installed pack; see \"error\" in the report above"
    );
    Ok(())
}

pub async fn update(args: PackUpdateArgs) -> Result<(), PackChangeError> {
    let (report, error) = update_report(args).await?;
    crate::report::print_json(&report)?;
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub async fn update_value(args: PackUpdateArgs) -> Result<Value, PackChangeError> {
    let (report, error) = update_report(args).await?;
    match error {
        Some(error) => Err(crate::report::pack_change_error_with_report(error, report)),
        None => Ok(report),
    }
}

async fn update_report(
    args: PackUpdateArgs,
) -> Result<(Value, Option<PackChangeError>), PackChangeError> {
    if !args.move_pin_tools.is_empty() && args.package.is_none() {
        return Err(anyhow::anyhow!("--move-pin-tools requires a named pack").into());
    }
    let home = gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
    let packs = outdated_packs(&args.scope, args.registry.as_deref()).await?;
    let client = RegistryClient::new(resolve_registry_url_for_home(
        args.registry.as_deref(),
        args.scope.graphql.is_none().then_some(home.as_path()),
    ));
    let selected = select_packs(&packs, args.package.as_deref())?;
    // A caller of one named pack, such as the shell or the desktop, drops the report, so its
    // failure is returned itself, after the report a person at the command line reads.
    let named = args.package.is_some();
    let mut own_failure = None;

    let mut updated = Vec::new();
    let mut failed = Vec::new();
    let mut current = Vec::new();
    let mut kept = Vec::new();
    for pack in selected {
        let coordinate = pack["pack"].as_str().unwrap_or_default().to_owned();
        if let Some(error) = pack["error"].as_str() {
            if named {
                own_failure = Some(anyhow::Error::msg(error.to_owned()).into());
            }
            failed.push(json!({ "pack": coordinate, "error": error }));
            continue;
        }
        if pack["outdated"] != true {
            current.push(coordinate);
            continue;
        }
        // Pinned: an unpinned install would resolve installed-first and
        // reinstall the version already there.
        let Some(latest) = pack["latest"].as_str() else {
            failed.push(json!({
                "pack": coordinate,
                "error": "the registry reported no latest version for this pack; run gents config pack outdated and retry",
            }));
            continue;
        };
        if let Some(refusal) = keep_reason(&client, pack, latest).await {
            kept.push(json!({
                "pack": coordinate,
                "installed": pack["installed"],
                "candidate": latest,
                "reason": refusal.to_string(),
            }));
            continue;
        }
        // Preserve dependency-only installs as `explicit: false` (so they stay
        // released with their last dependent) while keeping explicitly installed
        // packs' `HomePackInstall` records current on disk.
        let explicit = args.scope.graphql.is_none()
            && gents_pack::pack::read_home_install(&home, &coordinate)
                .ok()
                .flatten()
                .is_some();
        let install_args = PackInstallArgs {
            package: format!("{coordinate}@{latest}"),
            inference_slots: args.inference_slots.clone(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            scope: args.scope.clone(),
            output: JsonOutputFormat::Json,
            force_rebind_concrete_did: false,
            registry: args.registry.clone(),
            drift: args.drift,
            grant_authority: args.grant_authority,
            wire: Vec::new(),
            expect_digest: None,
            root_agents: None,
            move_pin_tools: args.move_pin_tools.clone(),
            explicit,
        };
        match super::install_value(install_args).await {
            Ok(_) => updated.push(coordinate),
            Err(error) => {
                failed.push(json!({ "pack": coordinate, "error": format!("{error:#}") }));
                if named {
                    own_failure = Some(error);
                }
            }
        }
    }

    let any_failed = !failed.is_empty();
    let mut report = json!({ "updated": updated, "failed": failed, "current": current });
    if !kept.is_empty() {
        report["kept"] = kept.into();
    }
    let error = if let Some(error) = own_failure {
        Some(error)
    } else if any_failed {
        Some(
            anyhow::anyhow!(
                "updating failed for at least one pack; see \"failed\" in the report above"
            )
            .into(),
        )
    } else {
        None
    };
    Ok((report, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn stored(version: &str, digest: &str) -> StoredName {
        StoredName {
            version: version.to_owned(),
            digest: digest.to_owned(),
        }
    }

    fn installed_pack(version: &str, digest: &str) -> InstalledPack {
        InstalledPack {
            coordinate: "demo/research".to_owned(),
            version: version.to_owned(),
            digest: digest.to_owned(),
            source: None,
        }
    }

    /* a version the store holds beside the installed one is reported, and
    the installed archive is never listed as another version of itself */
    #[test]
    fn stored_versions_beside_the_installed_one_are_reported() {
        let mut entry = json!({});
        stored_version_fields(
            &[
                stored("1.5.0", "sha256:b"),
                stored("1.4.0", "sha256:a"),
                stored("1.3.0", "sha256:c"),
            ],
            &installed_pack("1.4.0", "sha256:a"),
            &mut entry,
        );
        assert_eq!(entry["available_version"], "1.5.0");
        assert_eq!(
            entry["other_stored_versions"],
            json!([
                { "version": "1.5.0", "digest": "sha256:b" },
                { "version": "1.3.0", "digest": "sha256:c" },
            ])
        );
    }

    #[test]
    fn a_pack_with_nothing_stored_reports_no_stored_versions() {
        let mut entry = json!({});
        stored_version_fields(&[], &installed_pack("1.4.0", "sha256:a"), &mut entry);
        assert_eq!(entry["available_version"], Value::Null);
        assert_eq!(entry["other_stored_versions"], json!([]));
    }

    /* the archive is told missing by its digest, whatever the index says */
    #[test]
    fn an_install_whose_archive_is_gone_is_marked() {
        let home = tempfile::tempdir().unwrap();
        let store = HomeStore::read(home.path());
        let mut entry = json!({});
        store.describe(
            &installed_pack("1.4.0", &format!("sha256:{}", "a".repeat(64))),
            &mut entry,
        );
        assert_eq!(entry["archive_missing"], true);
        assert_eq!(entry["available_version"], Value::Null);
        assert_eq!(entry["other_stored_versions"], json!([]));
    }

    fn build_document_pack(version: &str) -> (Vec<u8>, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("demo_pack");
        std::fs::create_dir_all(&root).unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "name": "demo_pack",
            "version": version,
            "description": "A minimal document pack for the update end-to-end test",
            "authors": ["gents-ai contributors"],
            "tags": ["example"],
            "assets": ["README.md", "pack_config.json"],
            "dependencies": [],
            "config": "pack_config.json",
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let config = json!({
            "tools": [{ "tools_id": "demo-tools", "display_name": "No tools" }],
        });
        std::fs::write(root.join("README.md"), "# demo_pack").unwrap();
        std::fs::write(
            root.join("pack_config.json"),
            serde_json::to_vec_pretty(&config).unwrap(),
        )
        .unwrap();
        let (bytes, _) = gents_pack::pack::archive::pack_dir(&root).unwrap();
        let digest = gents_protocol::digest::sha256_hex(&bytes);
        (bytes, digest)
    }

    #[nuclei::test]
    async fn update_installs_a_newer_version_the_fake_registry_advertises() {
        let (old_bytes, old_digest) = build_document_pack("1.0.0");
        let (new_bytes, new_digest) = build_document_pack("1.1.0");

        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_path_buf();

        let cli = crate::runtime_cli::RuntimeCli::try_parse_from([
            "gents",
            "init",
            "--store-key-custody",
            "file",
            "--node-name",
            "updater",
            "--home",
            home_path.to_str().unwrap(),
        ])
        .unwrap();
        let crate::runtime_cli::RuntimeCommand::Init(init_args) = cli.command else {
            panic!("expected init")
        };
        crate::init::init(*init_args, &crate::init::NoopInitHooks)
            .await
            .expect("identity-only init");

        let scope = crate::args::ScopeArgs {
            home: Some(home_path),
            graphql: None,
            node_did: None,
        };

        let (registry_a, _state_a) =
            crate::test_support::serve_fake_pack("demo_pack", "1.0.0", old_bytes, old_digest).await;
        crate::report::capture_report(super::super::install(PackInstallArgs {
            package: "demo_pack".to_owned(),
            inference_slots: Vec::new(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            scope: scope.clone(),
            output: JsonOutputFormat::Json,
            force_rebind_concrete_did: false,
            registry: Some(registry_a),
            drift: crate::args::PackDriftArgs::default(),
            grant_authority: false,
            wire: Vec::new(),
            expect_digest: None,
            root_agents: None,
            move_pin_tools: Vec::new(),
            explicit: true,
        }))
        .await
        .expect("installing the old version");

        let (registry_b, _state_b) =
            crate::test_support::serve_fake_pack("demo_pack", "1.1.0", new_bytes, new_digest).await;
        let report = crate::report::capture_report(update(PackUpdateArgs {
            move_pin_tools: Vec::new(),
            package: None,
            inference_slots: Vec::new(),
            scope,
            registry: Some(registry_b),
            drift: crate::args::PackDriftArgs::default(),
            grant_authority: false,
        }))
        .await
        .expect("nothing should fail");

        assert_eq!(
            report,
            json!({ "updated": ["gents/demo_pack"], "failed": [], "current": [] })
        );
    }

    #[nuclei::test]
    async fn explicit_update_moves_only_the_named_tools_pin() {
        check_pin_update(false, Some("move-this-pin")).await;
    }

    #[nuclei::test]
    async fn explicit_update_preserves_the_pack_owned_tools_edits() {
        check_pin_update(true, Some("move-this-pin")).await;
    }

    #[nuclei::test]
    async fn update_without_pin_flag_keeps_existing_pins() {
        check_pin_update(false, None).await;
    }

    async fn check_pin_update(owns_tools: bool, move_pin: Option<&str>) {
        #[derive(clap::Parser)]
        struct ParseUpdate {
            #[command(flatten)]
            args: PackUpdateArgs,
        }
        use gents_documents::Tools;
        use gents_inference::resolved::ProviderProfilePolicy;
        use gents_store::collection::Collection;

        let name = "pin_move_fixture";
        let build = |version, response| {
            let directory = tempfile::tempdir().unwrap();
            std::fs::create_dir(directory.path().join("plugins")).unwrap();
            let mut manifest = serde_json::to_value(crate::test_support::plugin_manifest(
                "gents", name, "echo", version,
            ))
            .unwrap();
            let artifact = gents_pack::plugin::test_fixtures::build_plugin_afb(
                &gents_pack::plugin::test_fixtures::constant_output_wat(response),
            );
            let plugin_digest = format!(
                "sha256:{}",
                gents_pack::plugin::store::content_digest_hex(&artifact)
            );
            if owns_tools {
                let config_path = "pack_config.json";
                manifest["config"] = config_path.into();
                manifest["assets"]
                    .as_array_mut()
                    .unwrap()
                    .push(config_path.into());
                std::fs::write(directory.path().join(config_path), serde_json::to_vec(&json!({
                    "tools": [{
                        "tools_id": "move-this-pin", "display_name": format!("Pack settings {version}"),
                        "integrations": {"plugins": [{"plugin": "gents/echo", "digest": plugin_digest}]},
                    }],
                })).unwrap()).unwrap();
            }
            std::fs::write(
                directory.path().join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            std::fs::write(directory.path().join("README.md"), "Pin migration fixture").unwrap();
            std::fs::write(directory.path().join("plugins/echo.afb"), artifact).unwrap();
            let (bytes, _) = gents_pack::pack::archive::pack_dir(directory.path()).unwrap();
            let registry_digest = gents_protocol::digest::sha256_hex(&bytes);
            (bytes, registry_digest, plugin_digest)
        };
        let (old, old_archive_digest, old_pin) = build("1.0.0", br#"{"version":1}"#);
        let (new, new_archive_digest, new_pin) = build("1.1.0", br#"{"version":2}"#);
        let home = crate::test_support::initialized_home().await;
        let scope = home_scope(home.path());
        let (old_registry, _) =
            crate::test_support::serve_fake_pack(name, "1.0.0", old, old_archive_digest).await;
        crate::report::capture_report(super::super::install(install_from(
            name.into(),
            &scope,
            Some(old_registry),
        )))
        .await
        .unwrap();
        let (access, owner) = super::super::resolve_scope_owner(&scope).await.unwrap();
        let tools = |id| {
            serde_json::from_value::<Tools>(json!({
                "tools_id": id, "node_did": owner, "display_name": "Operator settings",
                "integrations": {"plugins": [{"plugin": "gents/echo", "digest": old_pin}]},
            }))
            .unwrap()
        };
        gents_documents::write_tools_document(
            &access,
            &tools("leave-this-pin"),
            &ProviderProfilePolicy,
        )
        .await
        .unwrap();
        if !owns_tools {
            gents_documents::write_tools_document(
                &access,
                &tools("move-this-pin"),
                &ProviderProfilePolicy,
            )
            .await
            .unwrap();
        }
        let read = async |access: &gents_store::config_client::ConfigAccess, id: &str| {
            let observed = access
                .transact_readonly("test.pin_update_tools", |txn| {
                    let owner = &owner;
                    Box::pin(async move {
                        gents_documents::read_desired_state_document_in_txn(
                            txn,
                            Collection::Tools,
                            owner,
                            id,
                        )
                        .await
                    })
                })
                .await
                .unwrap()
                .unwrap();
            serde_json::from_value::<Tools>(observed).unwrap()
        };
        let mut selected = read(&access, "move-this-pin").await;
        let untouched = read(&access, "leave-this-pin").await;
        access.local_node().unwrap().shutdown().await.unwrap();
        drop(access);

        let (registry, _) =
            crate::test_support::serve_fake_pack(name, "1.1.0", new, new_archive_digest).await;
        let mut argv = vec![
            "update",
            "gents/pin_move_fixture",
            "--home",
            home.path().to_str().unwrap(),
            "--registry",
            &registry,
        ];
        if let Some(tools_id) = move_pin {
            argv.extend(["--move-pin-tools", tools_id]);
        }
        let command = ParseUpdate::try_parse_from(argv).unwrap().args;
        let report = crate::report::capture_report(update(command))
            .await
            .unwrap();
        assert_eq!(report["updated"], json!(["gents/pin_move_fixture"]));

        let (access, _) = super::super::resolve_scope_owner(&scope).await.unwrap();
        if move_pin.is_some() {
            selected
                .integrations
                .as_mut()
                .unwrap()
                .plugins
                .as_mut()
                .unwrap()[0]
                .digest = Some(new_pin.clone());
        }
        if owns_tools {
            selected.display_name = Some("Pack settings 1.1.0".into());
        }
        assert_eq!(read(&access, "move-this-pin").await, selected);
        assert_eq!(read(&access, "leave-this-pin").await, untouched);
        access.local_node().unwrap().shutdown().await.unwrap();
        let installed =
            gents_pack::plugin::store::read_record(home.path(), "gents", "echo").unwrap();
        assert_eq!(installed.digest, new_pin);
    }

    /// An update reinstalls a documents dependency with `explicit: false`; it
    /// must stay a dependency, released with its last dependent.
    #[nuclei::test]
    async fn an_update_keeps_a_documents_dependency_released_with_its_dependent() {
        let home = tempfile::tempdir().unwrap();
        let scope = crate::args::ScopeArgs {
            home: Some(home.path().to_path_buf()),
            graphql: None,
            node_did: None,
        };
        let cli = crate::runtime_cli::RuntimeCli::try_parse_from([
            "gents",
            "init",
            "--store-key-custody",
            "file",
            "--node-name",
            "dep-updater",
            "--home",
            home.path().to_str().unwrap(),
        ])
        .unwrap();
        let crate::runtime_cli::RuntimeCommand::Init(init_args) = cli.command else {
            panic!("expected init")
        };
        crate::init::init(*init_args, &crate::init::NoopInitHooks)
            .await
            .expect("identity-only init");
        let node_did =
            gents_service::home_state::resolve_node_did(Some(home.path()), None).unwrap();
        let profile_id = format!("{node_did}:default-profile");
        // An identity-only init publishes no inference profile; the home's
        // client configures the one the worker slot names.
        {
            use gents_documents::apply_desired_state_plan;
            use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
            let (access, _) = crate::access::resolve_config_access(Some(home.path()), None)
                .await
                .unwrap();
            let backend_id = format!("{node_did}:default-backend");
            let documents = [
                (
                    gents_store::collection::Collection::InferenceBackend,
                    serde_json::json!({
                        "node_did": node_did, "backend_id": backend_id, "name": "Test inference",
                        "provider_kind": "OpenAiCompatible", "endpoint": "http://127.0.0.1:1/v1",
                        "auth": {"kind": "unauthenticated"},
                    }),
                ),
                (
                    gents_store::collection::Collection::InferenceProfile,
                    serde_json::json!({
                        "node_did": node_did, "profile_id": profile_id,
                        "backend_id": backend_id, "model_name": "test-model",
                    }),
                ),
            ];
            let plan = DesiredStateApplyPlan::new(
                documents
                    .into_iter()
                    .map(|(collection, value)| DesiredStateApplyDocument {
                        collection,
                        add: value.clone(),
                        update: value,
                    })
                    .collect(),
            )
            .unwrap();
            access
                .transact_write("test.pack_update.profile", |txn| {
                    let plan = &plan;
                    Box::pin(async move {
                        apply_desired_state_plan(
                            txn,
                            plan,
                            &gents_inference::resolved::ProviderProfilePolicy,
                        )
                        .await
                        .map(|_| ())
                    })
                })
                .await
                .unwrap();
            access
                .local_node()
                .unwrap()
                .shutdown()
                .await
                .expect("node shutdown");
        }
        let slot = format!("worker={profile_id}");
        let _ = super::super::test_support::fixture_pack_source("dependee_fixture", home.path());
        let install = |fixture: &str, explicit: bool| {
            let package = super::super::test_support::fixture_dir(fixture)
                .to_str()
                .unwrap()
                .to_owned();
            crate::report::capture_report(super::super::install(PackInstallArgs {
                package,
                inference_slots: vec![slot.clone()],
                dependency_variables: Vec::new(),
                bind_agents: Vec::new(),
                preview: false,
                scope: scope.clone(),
                output: JsonOutputFormat::Json,
                force_rebind_concrete_did: false,
                registry: Some("http://127.0.0.1:9".to_owned()),
                drift: crate::args::PackDriftArgs::default(),
                grant_authority: false,
                wire: Vec::new(),
                expect_digest: None,
                root_agents: None,
                move_pin_tools: Vec::new(),
                explicit,
            }))
        };
        install("dependent_fixture", true).await.unwrap();
        install("dependee_fixture", false).await.unwrap();

        let removed = crate::report::capture_report(super::super::remove::remove(
            crate::args::PackRemoveArgs {
                package: "fixture/dependent_fixture".to_owned(),
                scope,
                drift: crate::args::PackDriftArgs::default(),
            },
        ))
        .await
        .unwrap();
        let released: Vec<&Value> = removed["removed"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dependency| &dependency["pack"])
            .collect();
        assert_eq!(released, [&json!("fixture/dependee_fixture")], "{removed}");
    }

    /// A caller of one named pack's update, such as the shell or the desktop, drops the report, so
    /// its failure is the error itself rather than a pointer to "failed".
    #[nuclei::test]
    async fn a_named_update_tells_its_own_failure() {
        let home = tempfile::tempdir().unwrap();
        let scope = crate::args::ScopeArgs {
            home: Some(home.path().to_path_buf()),
            graphql: None,
            node_did: None,
        };
        let fixture = super::super::test_support::fixture_dir("assets_fixture");
        crate::report::capture_report(super::super::install(PackInstallArgs {
            package: fixture.to_str().unwrap().to_owned(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            inference_slots: Vec::new(),
            preview: false,
            scope: scope.clone(),
            output: JsonOutputFormat::Json,
            force_rebind_concrete_did: false,
            registry: None,
            drift: crate::args::PackDriftArgs::default(),
            grant_authority: false,
            wire: Vec::new(),
            expect_digest: None,
            root_agents: None,
            move_pin_tools: Vec::new(),
            explicit: true,
        }))
        .await
        .expect("installing an assets pack needs no node");
        let serve = |name: &'static str| {
            let digest = "0".repeat(64);
            let broken = b"not a pack".to_vec();
            crate::test_support::serve_fake_pack(name, "1.1.0", broken, digest)
        };
        let (broken, _broken) = serve("assets_fixture").await;
        let (elsewhere, _elsewhere) = serve("another_pack").await;
        let update_from = |registry| {
            let failed = crate::report::capture_report(update(PackUpdateArgs {
                move_pin_tools: Vec::new(),
                package: Some("fixture/assets_fixture".to_owned()),
                inference_slots: Vec::new(),
                scope: scope.clone(),
                registry: Some(registry),
                drift: crate::args::PackDriftArgs::default(),
                grant_authority: false,
            }));
            async move { format!("{:#}", failed.await.expect_err("the update fails")) }
        };

        let install = update_from(broken).await;
        let lookup = update_from(elsewhere).await;

        assert!(install.contains("refusing to install"), "{install}");
        assert!(lookup.contains("the registry has nothing at"), "{lookup}");
    }

    fn install_from(
        package: String,
        scope: &crate::args::ScopeArgs,
        registry: Option<String>,
    ) -> PackInstallArgs {
        PackInstallArgs {
            package,
            inference_slots: Vec::new(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            scope: scope.clone(),
            output: JsonOutputFormat::Json,
            force_rebind_concrete_did: false,
            registry,
            drift: crate::args::PackDriftArgs::default(),
            grant_authority: false,
            wire: Vec::new(),
            expect_digest: None,
            root_agents: None,
            move_pin_tools: Vec::new(),
            explicit: true,
        }
    }

    fn home_scope(home: &std::path::Path) -> crate::args::ScopeArgs {
        crate::args::ScopeArgs {
            home: Some(home.to_path_buf()),
            graphql: None,
            node_did: None,
        }
    }

    /// `fixture/assets_fixture` at `version`, its manifest declaring
    /// `declared` as the Gents release it was built for.
    fn assets_pack_declaring(version: &str, declared: Option<&Release>) -> tempfile::TempDir {
        let dir = super::super::test_support::assets_pack_dir("fixture", "assets_fixture", version);
        let path = dir.path().join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if let Some(declared) = declared {
            manifest["gents_version"] = declared.to_string().into();
        }
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        dir
    }

    /// Each case runs twice: once with a registry that advertises the
    /// candidate's `gents_version`, which decides before any download, and
    /// once with one that does not, which decides on the downloaded archive.
    #[nuclei::test]
    async fn update_decision_conforms_through_the_update_handler() {
        use gents_lean_vocab::families::pack_core_packs_update_decision as family;
        use gents_pack::pack::core_packs::{
            interface_admission, runtime_release, InterfaceAdmission,
        };

        let runtime = runtime_release();
        for case in family::cases() {
            let candidate: InterfaceAdmission = case.input.candidate;
            let declared = match candidate {
                InterfaceAdmission::Compatible => runtime,
                InterfaceAdmission::OlderMajor => Release {
                    major: runtime.major - 1,
                    minor: 0,
                    patch: 0,
                    rc: None,
                },
                InterfaceAdmission::TooNew => Release {
                    patch: runtime.patch + 1,
                    rc: None,
                    ..runtime
                },
            };
            assert_eq!(interface_admission(&runtime, Some(&declared)), candidate);

            for advertised in [false, true] {
                let home = tempfile::tempdir().unwrap();
                let scope = home_scope(home.path());
                let installed = assets_pack_declaring("1.0.0", None);
                crate::report::capture_report(super::super::install(install_from(
                    installed.path().to_str().unwrap().to_owned(),
                    &scope,
                    None,
                )))
                .await
                .expect("installing the current build");

                let newer = assets_pack_declaring("1.1.0", Some(&declared));
                let (bytes, _) =
                    gents_pack::pack::archive::format::pack_dir_for_any_interface(newer.path())
                        .unwrap();
                let digest = gents_protocol::digest::sha256_hex(&bytes);
                let (registry, state) = crate::test_support::serve_fake_pack_built_for(
                    "assets_fixture",
                    "1.1.0",
                    bytes,
                    digest,
                    advertised.then(|| declared.to_string()),
                )
                .await;
                let report = crate::report::capture_report(update(PackUpdateArgs {
                    move_pin_tools: Vec::new(),
                    package: None,
                    inference_slots: Vec::new(),
                    scope,
                    registry: Some(registry),
                    drift: crate::args::PackDriftArgs::default(),
                    grant_authority: false,
                }))
                .await
                .unwrap_or_else(|error| {
                    panic!("{candidate:?} (advertised: {advertised}): the update failed: {error:#}")
                });

                let named = |list: &str| {
                    report[list].as_array().into_iter().flatten().any(|entry| {
                        entry == "fixture/assets_fixture"
                            || entry["pack"] == "fixture/assets_fixture"
                    })
                };
                let decision = match (named("updated"), named("kept")) {
                    (true, false) => UpdateDecision::Take,
                    (false, true) => UpdateDecision::KeepInstalled,
                    _ => panic!(
                        "{candidate:?} (advertised: {advertised}): the update neither took nor kept the pack: {report}"
                    ),
                };
                let version = gents_pack::pack::list_home_installs(home.path())
                    .unwrap()
                    .into_iter()
                    .find(|record| record.coordinate == "fixture/assets_fixture")
                    .map(|record| record.version);
                let expected = match decision {
                    UpdateDecision::Take => "1.1.0",
                    UpdateDecision::KeepInstalled => "1.0.0",
                };
                assert_eq!(
                    version.as_deref(),
                    Some(expected),
                    "{candidate:?} (advertised: {advertised}): {report}"
                );
                if advertised && decision == UpdateDecision::KeepInstalled {
                    assert_eq!(
                        state.downloads.load(std::sync::atomic::Ordering::SeqCst),
                        0,
                        "{candidate:?}: an advertised release decides before any download"
                    );
                }
                case.check(decision);
            }
        }
    }

    #[nuclei::test]
    async fn installed_with_access_reads_an_install_without_a_local_home() {
        use gents_documents::test_support::SignedHome;
        use gents_pack::pack::{
            install_pack_documents, load_pack_config, DriftPolicy, PackIdentity, PackInstallOptions,
        };

        let remote = SignedHome::start("remote-pack-catalog", Default::default()).await;
        let owner = remote.node_did();
        let installer = tempfile::tempdir().unwrap();
        let pack =
            super::super::test_support::fixture_pack_source("shared_fixture", installer.path());
        let config = load_pack_config(
            pack.manifest(),
            &PackInstallOptions {
                node_did: owner.to_owned(),
            },
            &|path| Ok(pack.asset(path)?.to_vec()),
            &|_| None,
        )
        .unwrap();
        let identity = PackIdentity::new(pack.manifest(), pack.digest(), Vec::new());
        install_pack_documents(
            &remote.user_access,
            owner,
            &identity,
            &config,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();

        let (registry, _state) = crate::test_support::serve_fake_pack(
            "shared_fixture",
            &identity.version,
            Vec::new(),
            identity.digest.clone(),
        )
        .await;
        let report = crate::packs::installed_with_access(
            None,
            Some(registry),
            remote.user_access.clone(),
            owner.to_owned(),
        )
        .await
        .unwrap();
        let packs = report["packs"].as_array().unwrap();
        assert_eq!(packs.len(), 1, "{packs:?}");
        assert_eq!(packs[0]["pack"], identity.coordinate);
        assert_eq!(packs[0]["installed"], identity.version);
        assert_eq!(packs[0]["digest"], identity.digest);
        assert_eq!(packs[0]["description"], "A pack the fake registry serves");
        remote.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn outdated_lists_home_recorded_installs_without_opening_a_node() {
        let home = tempfile::tempdir().unwrap();
        let scope = crate::args::ScopeArgs {
            home: Some(home.path().to_path_buf()),
            graphql: None,
            node_did: None,
        };
        let fixture = super::super::test_support::fixture_dir("assets_fixture");
        crate::report::capture_report(super::super::install(PackInstallArgs {
            package: fixture.to_str().unwrap().to_owned(),
            inference_slots: Vec::new(),
            dependency_variables: Vec::new(),
            bind_agents: Vec::new(),
            preview: false,
            scope: scope.clone(),
            output: JsonOutputFormat::Json,
            force_rebind_concrete_did: false,
            registry: None,
            drift: crate::args::PackDriftArgs::default(),
            grant_authority: false,
            wire: Vec::new(),
            expect_digest: None,
            root_agents: None,
            move_pin_tools: Vec::new(),
            explicit: true,
        }))
        .await
        .expect("installing an assets pack needs no node");
        assert!(
            !gents_store::local::home::init_config_path(home.path()).is_file(),
            "an assets install never initializes the home"
        );

        let (registry, _state) = crate::test_support::serve_fake_pack(
            "assets_fixture",
            "1.0.0",
            Vec::new(),
            format!("sha256:{}", "a".repeat(64)),
        )
        .await;
        let report = crate::report::capture_report(outdated(PackOutdatedArgs {
            scope,
            registry: Some(registry),
        }))
        .await
        .expect("outdated must list the file-recorded install");
        let packs = report["packs"].as_array().unwrap();
        assert_eq!(packs.len(), 1, "{packs:?}");
        assert_eq!(packs[0]["pack"], "fixture/assets_fixture");
        assert_eq!(
            packs[0]["source"]["kind"], "local",
            "a pack installed from a path reports that it came from a file: {packs:?}"
        );
        assert_eq!(
            (&packs[0]["description"], &packs[0]["owner"]),
            (&json!("A pack the fake registry serves"), &json!("fixture")),
            "the registry's words on the pack come with the list: {packs:?}"
        );
        assert_eq!(
            (
                &packs[0]["archive_missing"],
                &packs[0]["available_version"],
                &packs[0]["other_stored_versions"]
            ),
            (&json!(false), &packs[0]["installed"], &json!([])),
            "the home's store holds the installed archive and no other: {packs:?}"
        );
        assert!(
            !home.path().join("data").exists(),
            "outdated never opened a node either"
        );
    }
}
