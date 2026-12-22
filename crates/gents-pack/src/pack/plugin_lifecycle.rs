use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;

use anyhow::{Context, Result};

use super::{HomePackInstall, InstalledPackPlugin, InstalledVia, PackChangeError, PackIdentity};
use crate::plugin::{install, store};
pub(super) use store::InstalledPlugin;

/// The published record of the installed plugin `namespace/name`.
pub(super) fn installed_plugin(
    home: &Path,
    namespace: &str,
    name: &str,
) -> Result<InstalledPlugin> {
    store::read_record(home, namespace, name)
}

/// Reviewed plugin records held by the staging owner until notification finishes.
/// The private fields prevent a caller from inventing installed manifest facts.
pub struct PluginStageChanges {
    pub(crate) previous: Vec<store::InstalledPlugin>,
    pub(crate) installed: Vec<store::InstalledPlugin>,
    pub(crate) dropped: Vec<store::InstalledPlugin>,
}

impl PluginStageChanges {
    pub fn has_dropped_plugins(&self) -> bool {
        !self.dropped.is_empty()
    }

    pub fn dropped_plugin_coordinates(&self) -> Vec<String> {
        self.dropped
            .iter()
            .map(|plugin| format!("{}/{}", plugin.namespace, plugin.name))
            .collect()
    }
}

/// How an install of a plugins or assets pack failed, by what it left: the
/// caller that staged anything for the new digests (a rebuild's moved pins)
/// keeps it only when the publication stayed.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The publication was rolled back or never made: the home holds what it
    /// held before.
    #[error(transparent)]
    NotInstalled(PackChangeError),
    /// The publication is final: the plugins are installed in the home at
    /// the new digests, and only the node's record of them was not
    /// confirmed.
    #[error("the pack was installed locally, but its node notification was not confirmed; retry the pack operation to reconcile the node record")]
    Retained(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl<E> From<E> for InstallError
where
    E: Into<PackChangeError>,
{
    fn from(error: E) -> Self {
        Self::NotInstalled(error.into())
    }
}

impl InstallError {
    /// The failure for a caller that does not act on what it left.
    pub fn into_change_error(self) -> PackChangeError {
        match self {
            Self::NotInstalled(error) => error,
            retained @ Self::Retained(_) => PackChangeError::Other(anyhow::Error::new(retained)),
        }
    }
}

/// The inference profiles a pack's plugin model slots bind to, and the node
/// `owner` whose profiles they are.
#[derive(Clone, Copy)]
pub struct PluginSlotBindings<'a> {
    pub owner: Option<&'a str>,
    pub bindings: &'a super::PackInferenceBindings,
}

pub struct PluginInstallOrigin<'a> {
    pub installed_via: InstalledVia,
    pub source: super::PackSource,
    pub lease_wait: std::time::Duration,
    pub held: Option<&'a dyn gents_store::identity::NodeIdentity>,
}

/// A local publication and its node notification share one owned task.
pub async fn install<F>(
    home: &Path,
    archive: &crate::pack::archive::PackArchive,
    consent: bool,
    slots: PluginSlotBindings<'_>,
    installed_via: InstalledVia,
    source: super::PackSource,
    notify: impl FnOnce(PackIdentity, PluginStageChanges) -> F + Send + 'static,
) -> Result<(HomePackInstall, Vec<store::InstalledPlugin>), PackChangeError>
where
    F: Future<Output = std::result::Result<(), super::PluginStoreChangeError>> + Send + 'static,
{
    install_with_lease_wait(
        home,
        archive,
        consent,
        slots,
        PluginInstallOrigin {
            installed_via,
            source,
            lease_wait: store::LEASE_WAIT,
            held: None,
        },
        notify,
    )
    .await
}

/// [`install`] with an explicit plugin-store lease wait budget.
pub async fn install_with_lease_wait<F>(
    home: &Path,
    archive: &crate::pack::archive::PackArchive,
    consent: bool,
    slots: PluginSlotBindings<'_>,
    origin: PluginInstallOrigin<'_>,
    notify: impl FnOnce(PackIdentity, PluginStageChanges) -> F + Send + 'static,
) -> Result<(HomePackInstall, Vec<store::InstalledPlugin>), PackChangeError>
where
    F: Future<Output = std::result::Result<(), super::PluginStoreChangeError>> + Send + 'static,
{
    install_final(
        &store::StoreWriter::Offline(home.to_owned()),
        archive,
        consent,
        slots,
        origin,
        notify,
    )
    .await
    .map_err(InstallError::into_change_error)
}

/// [`install`] by `writer`, with a failure that says what it left
/// ([`InstallError`]).
pub async fn install_final<F>(
    writer: &store::StoreWriter,
    archive: &crate::pack::archive::PackArchive,
    consent: bool,
    slots: PluginSlotBindings<'_>,
    origin: PluginInstallOrigin<'_>,
    notify: impl FnOnce(PackIdentity, PluginStageChanges) -> F + Send + 'static,
) -> Result<(HomePackInstall, Vec<store::InstalledPlugin>), InstallError>
where
    F: Future<Output = std::result::Result<(), super::PluginStoreChangeError>> + Send + 'static,
{
    if archive.manifest().has_documents() {
        return Err(anyhow::anyhow!("expected a pack without config documents").into());
    }
    install_owned(writer, archive, consent, slots, origin, notify).await
}

pub async fn install_plugin<F>(
    home: &Path,
    archive: &crate::pack::archive::PackArchive,
    consent: bool,
    source: super::PackSource,
    notify: impl FnOnce(PackIdentity, PluginStageChanges) -> F + Send + 'static,
) -> Result<(HomePackInstall, Vec<store::InstalledPlugin>)>
where
    F: Future<Output = std::result::Result<(), super::PluginStoreChangeError>> + Send + 'static,
{
    anyhow::ensure!(
        !archive.manifest().metadata.plugins.is_empty(),
        "pack carries no plugins"
    );
    install_owned(
        &store::StoreWriter::Offline(home.to_owned()),
        archive,
        consent,
        PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        PluginInstallOrigin {
            installed_via: InstalledVia::Operator,
            source,
            lease_wait: store::LEASE_WAIT,
            held: None,
        },
        notify,
    )
    .await
    .map_err(|error| error.into_change_error().into_anyhow())
}

async fn install_owned<F>(
    writer: &store::StoreWriter,
    archive: &crate::pack::archive::PackArchive,
    consent: bool,
    slots: PluginSlotBindings<'_>,
    origin: PluginInstallOrigin<'_>,
    notify: impl FnOnce(PackIdentity, PluginStageChanges) -> F + Send + 'static,
) -> Result<(HomePackInstall, Vec<store::InstalledPlugin>), InstallError>
where
    F: Future<Output = std::result::Result<(), super::PluginStoreChangeError>> + Send + 'static,
{
    let PluginInstallOrigin {
        installed_via,
        source,
        lease_wait,
        held,
    } = origin;
    let PluginSlotBindings { owner, bindings } = slots;
    if !bindings.is_empty() && !owner.is_some_and(|owner| !owner.is_empty()) {
        return Err(anyhow::anyhow!("plugin slot bindings require an owner").into());
    }
    let manifest = archive.manifest().clone();
    let digest = archive.digest().to_owned();
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let home = writer.home();
    let pack_identity = super::install_identity::decide_install_identity(
        Some(home),
        held,
        &coordinate,
        super::install_identity::PackResources::of(archive),
    )
    .map_err(anyhow::Error::new)?;
    let (root, cache_lease) = super::materialize::cached(home, archive)?;
    let relative_root = root
        .strip_prefix(home)
        .map_err(anyhow::Error::from)?
        .to_string_lossy()
        .into_owned();
    let mut assets = BTreeMap::new();
    for path in install::stage_asset_paths(&manifest)? {
        assets.insert(path.to_owned(), archive.asset(path)?.to_vec());
    }
    let writer = writer.clone();
    let owner = owner.unwrap_or_default().to_owned();
    let bindings = bindings.clone();
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome: std::result::Result<
            (HomePackInstall, Vec<store::InstalledPlugin>),
            InstallError,
        > = async move {
            let _cache_lease = cache_lease;
            let home = writer.home().to_owned();
            let stage = install::stage_pack_graph_with_wait(
                &writer,
                vec![install::PluginStageInput {
                    manifest: manifest.clone(),
                    digest: digest.clone(),
                    assets,
                    bindings,
                    variables: BTreeMap::new(),
                }],
                consent,
                &owner,
                lease_wait,
                gents_store::drop_cleanup::DropCleanup::on_current_runtime(),
            )
            .await?;
            let plugins = stage.installed.clone();
            let changes = PluginStageChanges {
                previous: stage.previous_plugins(),
                installed: plugins.clone(),
                dropped: stage.dropped.clone(),
            };
            let record = HomePackInstall {
                coordinate: coordinate.clone(),
                version: manifest.version.clone(),
                digest: digest.clone(),
                has_documents: manifest.has_documents(),
                assets: relative_root,
                dependency_assets: Vec::new(),
                plugins: plugins
                    .iter()
                    .map(|plugin| InstalledPackPlugin {
                        name: plugin.name.clone(),
                        digest: plugin.digest.clone(),
                    })
                    .collect(),
                installed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                installed_via: Some(installed_via),
                source: Some(source),
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity,
            };
            let publish_home = home.clone();
            let mut publish_record = record.clone();
            let previous = nuclei::task::spawn_blocking(move || -> Result<_> {
                let previous =
                    super::read_home_install_record(&publish_home, &publish_record.coordinate)?;
                super::home_install::record_source(&mut publish_record, previous.as_ref())?;
                let result = super::record_after_install(
                    &publish_home,
                    publish_record.clone(),
                    installed_via,
                    true,
                );
                if let Err(error) = result {
                    match &previous {
                        Some(previous) => super::write_home_install(&publish_home, previous)?,
                        None => {
                            super::forget_home_install(&publish_home, &publish_record.coordinate)?
                        }
                    }
                    return Err(error);
                }
                Ok((previous, publish_record))
            })
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
            let (previous, record) = match previous {
                Ok(previous) => previous,
                Err(error) => {
                    stage.finish(false).await?;
                    return Err(error
                        .context("publishing the local pack install record")
                        .into());
                }
            };
            let notification = if record.plugins.is_empty() && !changes.has_dropped_plugins() {
                Ok(())
            } else {
                notify(
                    PackIdentity::new(&manifest, &digest, record.plugins.clone()),
                    changes,
                )
                .await
            };
            if matches!(
                &notification,
                Err(super::PluginStoreChangeError::PinConflict(_)
                    | super::PluginStoreChangeError::Rejected(_))
            ) {
                let restore_home = home.clone();
                let restore_coordinate = coordinate.clone();
                let restored = nuclei::task::spawn_blocking(move || match previous {
                    Some(previous) => super::write_home_install(&restore_home, &previous),
                    None => super::forget_home_install(&restore_home, &restore_coordinate),
                })
                .join()
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
                stage.finish(false).await?;
                restored?;
                return notification
                    .map(|_| (record, plugins))
                    .map_err(|error| anyhow::Error::from(error).into());
            }
            stage.finish(true).await?;
            notification
                .map_err(|error| InstallError::Retained(anyhow::Error::from(error).into()))?;
            Ok((record, plugins))
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx
        .await
        .map_err(|_| anyhow::anyhow!("owned plugin installation task did not complete"))?
}

/// A plugins or assets pack as installed: its home record and the plugin
/// records published with it.
pub struct InstalledHomePack {
    pub record: HomePackInstall,
    pub plugins: Vec<store::InstalledPlugin>,
}

/// What installing `manifest` grants each of its plugins that asks for
/// anything: a successful install grants exactly what the plugin declares.
pub fn authority_asked(manifest: &super::PackManifest) -> Result<Vec<serde_json::Value>> {
    authority_asked_with_variables(manifest, &BTreeMap::new())
}

pub fn authority_asked_with_variables(
    manifest: &super::PackManifest,
    variables: &BTreeMap<String, Option<String>>,
) -> Result<Vec<serde_json::Value>> {
    let mut asked = Vec::new();
    for plugin in &manifest.metadata.plugins {
        if let Some((description, resolved_manifold)) =
            crate::plugin::authority::resolved_authority_description(plugin, variables)?
        {
            let manifold = plugin
                .manifold
                .is_some()
                .then(|| serde_json::to_value(&resolved_manifold))
                .transpose()?;
            asked.push(serde_json::json!({
                "plugin": format!("{}/{}", manifest.metadata.namespace, plugin.name),
                "granted": description,
                "manifold": manifold,
            }));
        }
    }
    Ok(asked)
}

/// Why the plugin store refuses `manifest`'s plugins under `consent`: a
/// plugin that asks for authority needs the operator's consent to it.
pub fn install_blockers(
    home: Option<&Path>,
    manifest: &super::PackManifest,
    consent: bool,
) -> Vec<serde_json::Value> {
    install_blockers_with_variables(home, manifest, &BTreeMap::new(), consent)
}

pub fn install_blockers_with_variables(
    home: Option<&Path>,
    manifest: &super::PackManifest,
    variables: &BTreeMap<String, Option<String>>,
    consent: bool,
) -> Vec<serde_json::Value> {
    manifest
        .metadata
        .plugins
        .iter()
        .filter_map(|plugin| {
            home.context("this runtime has no plugin home")
                .and_then(|home| {
                    let resolved =
                        crate::plugin::authority::resolve_plugin_variables(plugin, &|name| {
                            variables.get(name).cloned().flatten()
                        })?;
                    store::grant_on_install_with_variables(
                        home,
                        &manifest.metadata.namespace,
                        plugin,
                        &resolved,
                        consent,
                    )
                    .map_err(anyhow::Error::from)
                })
                .err()
                .map(
                    |error| serde_json::json!({"plugin":plugin.name,"reason":format!("{error:#}")}),
                )
        })
        .collect()
}

/// The plugins of `archive` another pack already owns in `home`. An artifact
/// the plugin runtime does not admit is an error, not a blocker.
pub fn admission_blockers(
    home: &Path,
    archive: &crate::pack::archive::PackArchive,
) -> Result<Vec<serde_json::Value>> {
    let manifest = archive.manifest();
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let mut blockers = Vec::new();
    for plugin in &manifest.metadata.plugins {
        if let Err(error) = store::check_plugin_ownership(
            home,
            &manifest.metadata.namespace,
            &plugin.name,
            &coordinate,
        ) {
            blockers.push(serde_json::json!({"plugin":plugin.name,"reason":format!("{error:#}")}));
        }
        install::admit(archive.asset(&plugin.artifact)?, plugin)?;
    }
    Ok(blockers)
}

/// The digest installing `archive` publishes for each of its plugins.
pub fn published_digests(
    archive: &crate::pack::archive::PackArchive,
) -> Result<BTreeMap<String, String>> {
    let manifest = archive.manifest();
    let mut digests = BTreeMap::new();
    for plugin in &manifest.metadata.plugins {
        digests.insert(
            format!("{}/{}", manifest.metadata.namespace, plugin.name),
            format!(
                "sha256:{}",
                store::content_digest_hex(archive.asset(&plugin.artifact)?)
            ),
        );
    }
    Ok(digests)
}

/// Releases the plugin store records `coordinate` still owns at the digests its
/// node record lists; records another pack or a newer install took over stay.
pub fn release_plugin_records(
    writer: &store::StoreWriter,
    coordinate: &str,
    plugins: &[InstalledPackPlugin],
) -> Result<Vec<InstalledPackPlugin>> {
    let guard = writer.try_lock()?;
    release_plugin_records_locked(&guard, writer.home(), coordinate, plugins)
}

pub(crate) fn release_plugin_records_locked(
    guard: &store::StoreGuard,
    home: &Path,
    coordinate: &str,
    plugins: &[InstalledPackPlugin],
) -> Result<Vec<InstalledPackPlugin>> {
    guard.for_home(home)?;
    let (namespace, _) = crate::pack::registry::split_pack_coordinate(coordinate);
    let mut released = Vec::new();
    for plugin in plugins {
        if store::remove_record_if_owned_locked(
            guard,
            home,
            namespace,
            &plugin.name,
            coordinate,
            &plugin.digest,
        )? {
            released.push(plugin.clone());
        }
    }
    Ok(released)
}

/// Deletes the artifact bytes of `plugins` that no plugin record uses any
/// more, and returns the digests released.
pub fn release_plugin_bytes(
    writer: &store::StoreWriter,
    plugins: &[InstalledPackPlugin],
) -> Result<Vec<String>> {
    store::release_unreferenced_bytes(
        writer,
        &plugins.iter().map(|plugin| plugin.digest.clone()).collect(),
    )
}

pub struct LocalPackRemoval {
    pub record: HomePackInstall,
    pub plugins: Vec<InstalledPackPlugin>,
    pub cache_error: Option<String>,
}

/// Cache cleanup stays under the publication exclusion so a concurrent reinstall cannot
/// republish into the cache while it is being retired.
pub fn remove_local<P>(
    home: &Path,
    coordinate: &str,
    prepare_cache: impl FnOnce(&HomePackInstall) -> Result<P>,
    cleanup_cache: impl FnOnce(P) -> Result<()>,
) -> Result<LocalPackRemoval> {
    let guard = store::try_lock_store(home)?;
    remove_local_locked(&guard, home, coordinate, prepare_cache, cleanup_cache)
}

pub fn remove_local_locked<P>(
    guard: &store::StoreGuard,
    home: &Path,
    coordinate: &str,
    prepare_cache: impl FnOnce(&HomePackInstall) -> Result<P>,
    cleanup_cache: impl FnOnce(P) -> Result<()>,
) -> Result<LocalPackRemoval> {
    guard.for_home(home)?;
    let record = super::read_home_install(home, coordinate)?
        .with_context(|| format!("{coordinate} is not installed"))?;
    let prepared_cache = prepare_cache(&record)?;
    let (namespace, _) = crate::pack::registry::split_pack_coordinate(coordinate);
    let mut previous = Vec::new();
    for plugin in &record.plugins {
        match store::read_record(home, namespace, &plugin.name) {
            Ok(existing) => previous.push(existing),
            Err(error) if store::is_not_found(&error) => {}
            Err(error) => return Err(error),
        }
    }
    let result = (|| {
        let mut removed = Vec::new();
        for plugin in &record.plugins {
            if store::remove_record_if_owned_locked(
                guard,
                home,
                namespace,
                &plugin.name,
                coordinate,
                &plugin.digest,
            )? {
                removed.push(plugin.clone());
            }
        }
        super::forget_home_install(home, coordinate)?;
        Ok(removed)
    })();
    match result {
        Ok(plugins) => {
            let cache_error = cleanup_cache(prepared_cache)
                .err()
                .map(|error| format!("{error:#}"));
            Ok(LocalPackRemoval {
                record,
                plugins,
                cache_error,
            })
        }
        Err(error) => {
            for plugin in previous {
                if let Err(restore) = store::write_record(home, &plugin) {
                    tracing::error!(%coordinate, %restore, "failed to restore plugin after removal error");
                }
            }
            if let Err(restore) = super::write_home_install(home, &record) {
                tracing::error!(%coordinate, %restore, "failed to restore home pin after removal error");
            }
            Err(error)
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod tests {
    #[cfg(test)]
    use super::*;
    use serde_json::json;

    #[nuclei::test]
    async fn plugin_install_records_source_and_prior_version() {
        let home = tempfile::tempdir().unwrap();
        let (_old, _, old_archive) = fixture("1.0.0", false);
        let (_new, _, new_archive) = fixture("2.0.0", false);
        let local = super::super::PackSource::local(Path::new("/private/pack.gents"));
        install(
            home.path(),
            &old_archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            InstalledVia::Operator,
            local.clone(),
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        let (installed, _) = install(
            home.path(),
            &new_archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            InstalledVia::Operator,
            super::super::PackSource::Store,
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_eq!(installed.source, Some(super::super::PackSource::Store));
        assert_eq!(installed.source_history[0].source, Some(local));
        assert_eq!(installed.source_history[0].version, "1.0.0");
        assert_eq!(
            super::super::read_home_install(home.path(), &installed.coordinate).unwrap(),
            Some(installed)
        );
    }

    /// An upgrade never rotates a pack's identity: a plugins-only version of a
    /// pack installed with documents keeps the binding the documents install
    /// recorded.
    #[nuclei::test]
    async fn a_plugins_only_version_keeps_the_binding_of_a_documents_install() {
        let home = crate::test_support::initialized_home("node");
        let runtime = gents_store::identity::KeyIdentity::load_existing(
            gents_store::local::home::default_key_path(home.path(), "node"),
            None,
        )
        .unwrap();
        let coordinate = "fixture/native_echo_pack";
        let binding = gents_store::identity::provision_pack_identity(&runtime, coordinate).unwrap();
        super::super::write_home_install(
            home.path(),
            &HomePackInstall {
                coordinate: coordinate.to_owned(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                has_documents: true,
                assets: String::new(),
                dependency_assets: Vec::new(),
                plugins: Vec::new(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                installed_via: Some(InstalledVia::Operator),
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: super::super::InstallationIdentity::of_binding(binding.clone()),
            },
        )
        .unwrap();

        let (_source, _, archive) = fixture("2.0.0", false);
        let (record, _) = install(
            home.path(),
            &archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_eq!(
            record.pack_identity,
            super::super::InstallationIdentity::of_binding(binding),
            "a plugins-only upgrade dropped the recorded binding"
        );
    }

    #[nuclei::test]
    async fn plugins_upgrade_uses_held_runtime_without_home_custody() {
        let key_home = crate::test_support::initialized_home("node");
        let runtime = gents_store::identity::KeyIdentity::load_existing(
            gents_store::local::home::default_key_path(key_home.path(), "node"),
            None,
        )
        .unwrap();
        let plugin_home = tempfile::tempdir().unwrap();
        let coordinate = "fixture/native_echo_pack";
        let binding = gents_store::identity::provision_pack_identity(&runtime, coordinate).unwrap();
        super::super::write_home_install(
            plugin_home.path(),
            &HomePackInstall {
                coordinate: coordinate.to_owned(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                has_documents: true,
                assets: String::new(),
                dependency_assets: Vec::new(),
                plugins: Vec::new(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                installed_via: Some(InstalledVia::Operator),
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: super::super::InstallationIdentity::of_binding(binding.clone()),
            },
        )
        .unwrap();

        let (_source, _, archive) = fixture("2.0.0", false);
        let (record, _) = install_final(
            &store::StoreWriter::Runtime(store::StoreReadPin::capture(plugin_home.path())),
            &archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            PluginInstallOrigin {
                installed_via: InstalledVia::SelfConfig,
                source: super::super::PackSource::Local { file_name: None },
                lease_wait: store::LEASE_WAIT,
                held: Some(&runtime),
            },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_eq!(
            record.pack_identity,
            super::super::InstallationIdentity::of_binding(binding),
        );
    }

    #[nuclei::test]
    async fn plugin_bindings_without_owner_are_refused_before_publication() {
        let (_source, _, archive) = fixture("1.0.0", false);
        let home = tempfile::tempdir().unwrap();
        let error = install(
            home.path(),
            &archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::from([("model".into(), "profile".into())]),
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { panic!("refused install must not notify") },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("bindings require an owner"));
        assert!(store::list_records(home.path()).unwrap().is_empty());
    }

    #[test]
    fn plugin_staging_excludes_unrelated_pack_assets() {
        let (_source, _, archive) = fixture("1.0.0", false);
        let mut manifest = archive.manifest().clone();
        manifest
            .metadata
            .assets
            .push("models/large-weights.bin".into());
        manifest.schemas.push("schemas/types.graphql".into());
        manifest.metadata.plugins[0].instructions = Some("instructions/plugin.md".into());
        let paths = install::stage_asset_paths(&manifest).unwrap();
        assert!(paths.contains("plugins/native_echo.afb"));
        assert!(paths.contains("instructions/plugin.md"));
        assert!(paths.contains("schemas/types.graphql"));
        assert!(!paths.contains("models/large-weights.bin"));
        assert!(!paths.contains("README.md"));
    }

    pub fn fixture(
        version: &str,
        authority: bool,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::pack::archive::PackArchive,
    ) {
        fixture_with_output(version, authority, br#"{"native_pack_echo":"ok"}"#)
    }

    /// The fixture pack whose plugin returns `output`: a different output is
    /// a different artifact digest.
    pub fn fixture_with_output(
        version: &str,
        authority: bool,
        output: &[u8],
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::pack::archive::PackArchive,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("plugins")).unwrap();
        let wat = crate::plugin::test_fixtures::constant_output_wat(output);
        let afb = crate::plugin::test_fixtures::build_plugin_afb(&wat);
        std::fs::write(source.join("plugins/native_echo.afb"), afb).unwrap();
        let mut plugin = json!({"name":"native_echo","description":"Deterministic sealed native pack fixture","artifact":"plugins/native_echo.afb","language":"rust","input_schema":{"type":"object","properties":{},"additionalProperties":false}});
        if authority {
            plugin["manifold"] = json!({"fs":"None","net":{"OutboundHttp":["https://example.invalid"]},"env":"None","crypto":false,"child_process":false});
        }
        let manifest = json!({"manifest_version":1,"name":"native_echo_pack","namespace":"fixture","version":version,"description":"Offline native pack lifecycle fixture","authors":["gents-ai"],"assets":["README.md","plugins/native_echo.afb"],"plugins":[plugin]});
        std::fs::write(
            source.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            source.join("README.md"),
            b"Offline deterministic plugin fixture.\n",
        )
        .unwrap();
        let (bytes, _) = crate::pack::archive::pack_dir(&source).unwrap();
        let artifact = dir.path().join("native_echo.pack");
        std::fs::write(&artifact, &bytes).unwrap();
        let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        (dir, artifact, archive)
    }

    pub fn two_plugin_fixture(
        version: &str,
        output_a: &[u8],
        output_b: &[u8],
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::pack::archive::PackArchive,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("plugins")).unwrap();
        for (name, output) in [("alpha", output_a), ("beta", output_b)] {
            let wat = crate::plugin::test_fixtures::constant_output_wat(output);
            let afb = crate::plugin::test_fixtures::build_plugin_afb(&wat);
            std::fs::write(source.join(format!("plugins/{name}.afb")), afb).unwrap();
        }
        let plugin = |name: &str| {
            json!({
                "name": name,
                "description": "Deterministic two-plugin fixture",
                "artifact": format!("plugins/{name}.afb"),
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}, "additionalProperties": false}
            })
        };
        let manifest = json!({
            "manifest_version": 1,
            "name": "two_plugin_pack",
            "namespace": "fixture",
            "version": version,
            "description": "Offline two-plugin fixture",
            "authors": ["gents-ai"],
            "assets": ["README.md", "plugins/alpha.afb", "plugins/beta.afb"],
            "plugins": [plugin("alpha"), plugin("beta")]
        });
        std::fs::write(
            source.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            source.join("README.md"),
            b"Offline deterministic two-plugin fixture.\n",
        )
        .unwrap();
        let (bytes, _) = crate::pack::archive::pack_dir(&source).unwrap();
        let artifact = dir.path().join("two_plugin.pack");
        std::fs::write(&artifact, &bytes).unwrap();
        let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
        (dir, artifact, archive)
    }

    #[nuclei::test]
    async fn plugin_lifecycle_keeps_local_publication_after_notification_failure_or_cancellation() {
        let home = tempfile::tempdir().unwrap();
        let (_dir, _path, archive) = fixture("1.0.0", false);
        let coordinate = "fixture/native_echo_pack";
        let error = install_final(
            &store::StoreWriter::Runtime(store::StoreReadPin::capture(home.path())),
            &archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            PluginInstallOrigin {
                installed_via: InstalledVia::Operator,
                source: super::super::PackSource::Local { file_name: None },
                lease_wait: store::LEASE_WAIT,
                held: None,
            },
            |_, _| async {
                Err(super::super::PluginStoreChangeError::Unconfirmed(
                    anyhow::anyhow!("notification failed"),
                ))
            },
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("installed locally"));
        assert!(
            matches!(error, InstallError::Retained(_)),
            "an unconfirmed notification is the typed retained publication"
        );
        let (_refused_dir, _, refused) = fixture("3.0.0", false);
        let rolled_back = install_final(
            &store::StoreWriter::Runtime(store::StoreReadPin::capture(home.path())),
            &refused,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            PluginInstallOrigin {
                installed_via: InstalledVia::Operator,
                source: super::super::PackSource::Local { file_name: None },
                lease_wait: store::LEASE_WAIT,
                held: None,
            },
            |_, _| async {
                Err(super::super::PluginStoreChangeError::PinConflict(
                    "pin conflict".into(),
                ))
            },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(rolled_back, InstallError::NotInstalled(_)),
            "a refused notification rolls the publication back"
        );
        assert_eq!(
            store::read_record(home.path(), "fixture", "native_echo")
                .unwrap()
                .version,
            "1.0.0"
        );
        let first = super::super::read_home_install(home.path(), coordinate)
            .unwrap()
            .expect("local pin survives a failed notification");
        assert_eq!(first.version, "1.0.0");
        assert_eq!(first.digest, archive.digest());
        let first_plugin = store::read_record(home.path(), "fixture", "native_echo").unwrap();
        assert_eq!(first_plugin.version, "1.0.0");
        let (before, _) = install(
            home.path(),
            &archive,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_eq!(before.version, "1.0.0");
        let plugin_before = store::read_record(home.path(), "fixture", "native_echo").unwrap();
        assert_eq!(plugin_before.version, "1.0.0");
        let (_dir2, _, updated) = fixture("2.0.0", false);
        let updated_digest = updated.digest().to_owned();
        let reached = std::sync::Arc::new(nuclei::sync::Notify::new());
        let release = std::sync::Arc::new(nuclei::sync::Notify::new());
        let completed = std::sync::Arc::new(nuclei::sync::Notify::new());
        let home_path = home.path().to_owned();
        let mut caller = nuclei::spawn({
            let reached = reached.clone();
            let release = release.clone();
            let completed = completed.clone();
            async move {
                install(
                    &home_path,
                    &updated,
                    false,
                    PluginSlotBindings {
                        owner: None,
                        bindings: &BTreeMap::new(),
                    },
                    InstalledVia::Operator,
                    super::super::PackSource::Local { file_name: None },
                    move |_, _| async move {
                        reached.notify_one();
                        release.notified().await;
                        completed.notify_one();
                        Ok(())
                    },
                )
                .await
            }
        });
        nuclei::time::timeout(std::time::Duration::from_secs(10), async {
            nuclei::select! {
                _ = reached.notified() => {},
                result = &mut caller => panic!("installation ended before notification: {result:?}"),
            }
        }).await.expect("installation did not reach notification");
        caller.abort();
        assert!(caller.join().await.unwrap_err().is_cancelled());
        let after_cancel = super::super::read_home_install(home.path(), coordinate)
            .unwrap()
            .unwrap();
        assert_eq!(after_cancel.version, "2.0.0");
        assert_eq!(after_cancel.digest, updated_digest);
        let plugin_after_cancel =
            store::read_record(home.path(), "fixture", "native_echo").unwrap();
        assert_eq!(plugin_after_cancel.version, "2.0.0");
        release.notify_one();
        completed.notified().await;
    }

    #[nuclei::test]
    async fn plugin_lifecycle_refuses_authority_and_cross_pack_ownership() {
        let home = tempfile::tempdir().unwrap();
        let (_dir, _, protected) = fixture("1.0.0", true);
        assert!(install(
            home.path(),
            &protected,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new()
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) }
        )
        .await
        .is_err());
        assert!(store::list_records(home.path()).unwrap().is_empty());
        let (_dir2, _, sealed) = fixture("1.0.0", false);
        let _error = install(
            home.path(),
            &sealed,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        let mut record = store::read_record(home.path(), "fixture", "native_echo").unwrap();
        record.owner_pack_coordinate = Some("fixture/other".into());
        store::write_record(home.path(), &record).unwrap();
        assert!(install(
            home.path(),
            &sealed,
            false,
            PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new()
            },
            InstalledVia::Operator,
            super::super::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) }
        )
        .await
        .is_err());
        assert_eq!(
            store::read_record(home.path(), "fixture", "native_echo").unwrap(),
            record
        );
    }
}

#[cfg(test)]
mod pushdown_tests;
