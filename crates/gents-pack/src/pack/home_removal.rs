use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;
use gents_store::local::file_lock::FileLock;
use serde::{Deserialize, Serialize};

use super::materialize::{cache_root, cache_root_disposition, lock_exclusive, CacheRelease};
use super::{HomePackInstall, InstalledPackPlugin};
use crate::plugin::store::{StoreGuard, StoreWriter};

pub struct PreparedCacheRelease {
    root: PathBuf,
    disposition: CacheRelease,
    _lock: Option<FileLock>,
}

impl PreparedCacheRelease {
    pub fn finish(self) -> Result<CacheRelease> {
        match self.disposition {
            CacheRelease::Removed => {
                std::fs::remove_dir_all(&self.root)
                    .with_context(|| format!("removing {}", self.root.display()))?;
                Ok(CacheRelease::Removed)
            }
            CacheRelease::Retained(reason) => Ok(CacheRelease::Retained(reason)),
        }
    }
}

pub fn prepare_recorded_cache(
    home: &Path,
    coordinate: &str,
    record: &HomePackInstall,
) -> Result<PreparedCacheRelease> {
    anyhow::ensure!(
        record.coordinate == coordinate,
        "pack receipt coordinate mismatch"
    );
    let (namespace, name) = super::registry::split_pack_coordinate(coordinate);
    let expected = cache_root(Path::new(""), namespace, name, &record.digest)?;
    let recorded = Path::new(&record.assets);
    let unscoped = Path::new(gents_store::local::home::PACKS_DIR_NAME)
        .join(name)
        .join(super::archive::digest_hex(&record.digest)?);
    anyhow::ensure!(
        recorded == expected || recorded == unscoped,
        "{coordinate}'s recorded asset path {} does not match {}",
        recorded.display(),
        expected.display()
    );
    let root = home.join(recorded);
    let Some(parent) = root.parent().filter(|parent| parent.is_dir()) else {
        return Ok(PreparedCacheRelease {
            root,
            disposition: CacheRelease::Retained("already absent"),
            _lock: None,
        });
    };
    let lock = lock_exclusive(parent)?;
    let disposition = cache_root_disposition(&root, || {
        if recorded == unscoped {
            let archive = super::store::PackStore::new(home).open(&record.digest)?;
            anyhow::ensure!(
                archive.manifest().metadata.namespace == namespace
                    && archive.manifest().name == name,
                "{coordinate}'s recorded asset digest belongs to a different pack"
            );
            for path in super::declared_paths(archive.manifest()) {
                anyhow::ensure!(
                    std::fs::read(root.join(&path))? == archive.asset(&path)?,
                    "{coordinate}'s recorded asset {path} does not match {}",
                    record.digest
                );
            }
        }
        Ok(())
    })?;
    Ok(PreparedCacheRelease {
        root,
        disposition,
        _lock: Some(lock),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedAssets {
    pub item: String,
    pub reason: String,
}

/// An assets or plugins pack released from the node home.
#[derive(Debug, Clone, Serialize)]
pub struct HomeRemoval {
    pub record: HomePackInstall,
    pub plugins: Vec<InstalledPackPlugin>,
    pub assets: Vec<String>,
    pub retained: Vec<RetainedAssets>,
    pub plugin_bytes: Vec<String>,
    pub archives: Vec<String>,
}

/// Removes `coordinate`'s home record, the plugin records it owns and its
/// asset cache under `guard`, provided the record still equals `checked`
/// (the record whose plugins the caller found unreferenced under the same
/// guard). Plugin bytes and archives nothing else references are released
/// after; `access` is the node whose installations may still reference an
/// archive.
pub async fn remove_checked(
    guard: StoreGuard,
    home: &Path,
    coordinate: &str,
    checked: HomePackInstall,
    access: Option<&ConfigAccess>,
) -> Result<HomeRemoval> {
    let mut removal =
        remove_checked_keeping_bytes(guard, home, coordinate, checked, access).await?;
    release_removed_plugin_bytes(&StoreWriter::Offline(home.to_owned()), &mut removal)?;
    Ok(removal)
}

/// [`remove_checked`] without releasing the plugin bytes: a caller that must
/// first record the plugins' retirement on the node releases them after,
/// with [`release_removed_plugin_bytes`], so a retirement the node did not
/// record leaves the bytes it still lists.
pub async fn remove_checked_keeping_bytes(
    guard: StoreGuard,
    home: &Path,
    coordinate: &str,
    checked: HomePackInstall,
    access: Option<&ConfigAccess>,
) -> Result<HomeRemoval> {
    let mut retained = Vec::new();
    let mut assets = Vec::new();
    let removal = super::plugin_lifecycle::remove_local_locked(
        &guard,
        home,
        coordinate,
        |record| {
            anyhow::ensure!(
                record == &checked,
                "{coordinate} changed while checking plugin references; retry removal"
            );
            Ok((
                prepare_recorded_cache(home, coordinate, record)?,
                record.assets.clone(),
            ))
        },
        |(prepared, recorded_assets)| {
            match prepared.finish()? {
                CacheRelease::Removed => assets.push(recorded_assets),
                CacheRelease::Retained(reason) => retained.push(RetainedAssets {
                    item: recorded_assets,
                    reason: reason.to_owned(),
                }),
            }
            Ok(())
        },
    )?;
    drop(guard);
    if let Some(reason) = removal.cache_error {
        retained.push(RetainedAssets {
            item: removal.record.assets.clone(),
            reason,
        });
    }
    let archives = release_archives(
        home,
        access,
        &BTreeSet::from([removal.record.digest.clone()]),
    )
    .await
    .context("the local pack was removed, but unreferenced archive cleanup did not finish")?;
    Ok(HomeRemoval {
        record: removal.record,
        plugins: removal.plugins,
        assets,
        retained,
        plugin_bytes: Vec::new(),
        archives,
    })
}

/// Releases the plugin bytes of a [`remove_checked_keeping_bytes`] removal
/// that nothing else references.
pub fn release_removed_plugin_bytes(writer: &StoreWriter, removal: &mut HomeRemoval) -> Result<()> {
    let plugin_digests = removal
        .record
        .plugins
        .iter()
        .map(|plugin| plugin.digest.clone())
        .collect();
    removal.plugin_bytes = release_plugin_bytes(writer, &plugin_digests).context(
        "the local pack was removed, but unreferenced plugin-byte cleanup did not finish",
    )?;
    Ok(())
}

pub fn release_plugin_bytes(
    writer: &StoreWriter,
    digests: &BTreeSet<String>,
) -> Result<Vec<String>> {
    if digests.is_empty() {
        return Ok(Vec::new());
    }
    crate::plugin::store::release_unreferenced_bytes(writer, digests)
}

/// Deletes each stored archive in `digests` that no home record and no
/// installation on `node` references, and returns the digests released.
pub async fn release_archives(
    home: &Path,
    node: Option<&ConfigAccess>,
    digests: &BTreeSet<String>,
) -> Result<Vec<String>> {
    if digests.is_empty() {
        return Ok(Vec::new());
    }
    let referenced = super::referenced_pack_digests(home, node).await?;
    let home = home.to_owned();
    let digests = digests.clone();
    nuclei::task::spawn_blocking(move || {
        let store = super::store::PackStore::new(&home);
        let mut released = Vec::new();
        for digest in &digests {
            if referenced.contains(digest) {
                continue;
            }
            if store.release(digest)? {
                released.push(digest.clone());
            }
        }
        released.sort();
        Ok(released)
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("archive release task failed: {error}"))?
}

/// What a removed documents pack released from the node home.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentsRelease {
    pub plugins: Vec<InstalledPackPlugin>,
    pub dependency_plugins: Vec<Vec<InstalledPackPlugin>>,
    pub plugin_bytes: Vec<String>,
    pub archives: Vec<String>,
    #[serde(default)]
    pub assets: Vec<String>,
    #[serde(default)]
    pub retained: Vec<RetainedAssets>,
}

/// The pack identifiers, plugin records and archive digests a removed
/// documents pack and its released dependencies hand to home-side cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleasedPackSpec {
    pub pack: String,
    pub plugins: Vec<InstalledPackPlugin>,
    pub digests: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<ReleasedPackSpec>,
}

impl From<&super::RemoveReport> for ReleasedPackSpec {
    fn from(report: &super::RemoveReport) -> Self {
        Self {
            pack: report.pack.clone(),
            plugins: report.documents.plugins.clone(),
            digests: report.digests.clone(),
            dependencies: report.dependencies.iter().map(Self::from).collect(),
        }
    }
}

fn validate_pack_coordinate(coordinate: &str) -> Result<(&str, &str)> {
    let (namespace, name) = coordinate.split_once('/').with_context(|| {
        format!("invalid pack coordinate {coordinate:?}: expected namespace/name")
    })?;
    anyhow::ensure!(
        !name.contains('/')
            && gents_documents::pack_spec::is_valid_pack_name(namespace)
            && gents_documents::pack_spec::is_valid_pack_name(name),
        "invalid pack coordinate {coordinate:?}"
    );
    Ok((namespace, name))
}

impl ReleasedPackSpec {
    /// Validates every pack coordinate and plugin name in `self` and its
    /// dependencies before any store or filesystem access.
    pub fn validate(&self) -> Result<()> {
        validate_pack_coordinate(&self.pack)?;
        for plugin in &self.plugins {
            anyhow::ensure!(
                gents_documents::pack_spec::is_valid_pack_name(&plugin.name),
                "invalid plugin name {:?}",
                plugin.name
            );
        }
        for dependency in &self.dependencies {
            dependency.validate()?;
        }
        Ok(())
    }

    /// Every spec node in pre-order (root and transitive dependencies).
    pub fn nodes(&self) -> Vec<&ReleasedPackSpec> {
        let mut out = vec![self];
        for dependency in &self.dependencies {
            out.extend(dependency.nodes());
        }
        out
    }

    /// Every pack coordinate named by this removal (root and released
    /// dependencies).
    pub fn coordinates(&self) -> Vec<&str> {
        self.nodes()
            .into_iter()
            .map(|node| node.pack.as_str())
            .collect()
    }

    /// Every `namespace/plugin` coordinate shipped by this removal (root and
    /// released dependencies).
    pub fn plugin_coordinates(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for node in self.nodes() {
            let (namespace, _) = super::registry::split_pack_coordinate(&node.pack);
            for plugin in &node.plugins {
                out.insert(format!("{namespace}/{}", plugin.name));
            }
        }
        out
    }
}

/// Home-state facts observed under the exclusive plugin store lock before
/// executing a hosted documents pack release.
#[derive(Debug, Clone, Default)]
pub struct DocumentsReleaseInspection {
    /// Union of plugin coordinates declared in the request and recorded in any
    /// matching `Documents` home install on disk.
    pub plugins: BTreeSet<String>,
    /// Coordinates in the request that currently belong to a live non-`Documents`
    /// home install (`Assets` or `Plugins`).
    pub non_documents: Vec<String>,
}

/// Inspects on-disk `HomePackInstall` records under `guard` so a hosted
/// release cannot wipe a live non-`Documents` pack or bypass plugin-selection
/// checks by omitting `spec.plugins`.
pub fn inspect_documents_release_locked(
    guard: &StoreGuard,
    home: &Path,
    spec: &ReleasedPackSpec,
) -> Result<DocumentsReleaseInspection> {
    guard.for_home(home)?;
    spec.validate()?;
    let mut plugins = spec.plugin_coordinates();
    let mut non_documents = Vec::new();
    for node in spec.nodes() {
        if let Some(record) = super::read_home_install(home, &node.pack)? {
            if !record.has_documents {
                non_documents.push(record.coordinate);
            } else {
                let (namespace, _) = super::registry::split_pack_coordinate(&node.pack);
                for plugin in &record.plugins {
                    plugins.insert(format!("{namespace}/{}", plugin.name));
                }
            }
        }
    }
    Ok(DocumentsReleaseInspection {
        plugins,
        non_documents,
    })
}

fn prepare_dependency_cache(
    home: &Path,
    coordinate: &str,
    recorded_assets: &str,
) -> Result<PreparedCacheRelease> {
    let (namespace, name) = super::registry::split_pack_coordinate(coordinate);
    anyhow::ensure!(
        gents_documents::pack_spec::is_valid_pack_name(namespace)
            && gents_documents::pack_spec::is_valid_pack_name(name),
        "invalid dependency pack coordinate {coordinate:?}"
    );
    let prefix = Path::new(gents_store::local::home::PACKS_DIR_NAME)
        .join(namespace)
        .join(name);
    let recorded = Path::new(recorded_assets);
    let remainder = recorded.strip_prefix(&prefix).with_context(|| {
        format!(
            "{coordinate}'s recorded dependency asset path {} does not stay under {}",
            recorded.display(),
            prefix.display()
        )
    })?;
    let mut components = remainder.components();
    let Some(std::path::Component::Normal(hex)) = components.next() else {
        anyhow::bail!(
            "{coordinate}'s recorded dependency asset path {recorded_assets:?} is invalid"
        );
    };
    let hex = hex
        .to_str()
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .with_context(|| {
            format!(
                "{coordinate}'s recorded dependency asset digest {recorded_assets:?} is invalid"
            )
        })?;
    anyhow::ensure!(
        components.next().is_none(),
        "{coordinate}'s recorded dependency asset path {recorded_assets:?} has extra components"
    );
    let root = home.join(&prefix).join(hex);
    let Some(parent) = root.parent().filter(|parent| parent.is_dir()) else {
        return Ok(PreparedCacheRelease {
            root,
            disposition: CacheRelease::Retained("already absent"),
            _lock: None,
        });
    };
    let lock = lock_exclusive(parent)?;
    let disposition = cache_root_disposition(&root, || Ok(()))?;
    Ok(PreparedCacheRelease {
        root,
        disposition,
        _lock: Some(lock),
    })
}

fn release_documents_caches(
    home: &Path,
    records: &[HomePackInstall],
) -> Result<(Vec<String>, Vec<RetainedAssets>)> {
    if records.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut still_referenced = BTreeSet::new();
    for surviving in super::list_home_installs(home)? {
        if !surviving.assets.is_empty() {
            still_referenced.insert(surviving.assets);
        }
        for (_, dep_assets) in surviving.dependency_assets {
            if !dep_assets.is_empty() {
                still_referenced.insert(dep_assets);
            }
        }
    }
    let mut assets = Vec::new();
    let mut retained = Vec::new();
    let mut seen = BTreeSet::new();
    for record in records {
        if !record.assets.is_empty()
            && !still_referenced.contains(&record.assets)
            && seen.insert(record.assets.clone())
        {
            match prepare_recorded_cache(home, &record.coordinate, record)
                .and_then(PreparedCacheRelease::finish)
            {
                Ok(CacheRelease::Removed) => assets.push(record.assets.clone()),
                Ok(CacheRelease::Retained(reason)) => retained.push(RetainedAssets {
                    item: record.assets.clone(),
                    reason: reason.to_owned(),
                }),
                Err(error) => retained.push(RetainedAssets {
                    item: record.assets.clone(),
                    reason: format!("{error:#}"),
                }),
            }
        }
        for (dep_coordinate, dep_assets) in &record.dependency_assets {
            if dep_assets.is_empty()
                || still_referenced.contains(dep_assets)
                || !seen.insert(dep_assets.clone())
            {
                continue;
            }
            match prepare_dependency_cache(home, dep_coordinate, dep_assets)
                .and_then(PreparedCacheRelease::finish)
            {
                Ok(CacheRelease::Removed) => assets.push(dep_assets.clone()),
                Ok(CacheRelease::Retained(reason)) => retained.push(RetainedAssets {
                    item: dep_assets.clone(),
                    reason: reason.to_owned(),
                }),
                Err(error) => retained.push(RetainedAssets {
                    item: dep_assets.clone(),
                    reason: format!("{error:#}"),
                }),
            }
        }
    }
    Ok((assets, retained))
}

/// After `report`'s removal transaction retired its plugins (Lean
/// `Configuration.decidePluginRetirement`), forgets its home record and
/// releases its plugin records, materialized asset caches, and the plugin
/// bytes and archives nothing else references.
pub async fn release_documents_pack(
    writer: &StoreWriter,
    access: Option<&ConfigAccess>,
    report: &super::RemoveReport,
) -> Result<DocumentsRelease> {
    let spec = ReleasedPackSpec::from(report);
    release_documents_pack_spec(writer, access, &spec).await
}

/// [`release_documents_pack`] driven by a [`ReleasedPackSpec`], shared by
/// local removal and the host's `/packs/release` endpoint.
pub async fn release_documents_pack_spec(
    writer: &StoreWriter,
    access: Option<&ConfigAccess>,
    spec: &ReleasedPackSpec,
) -> Result<DocumentsRelease> {
    spec.validate()?;
    let guard = writer
        .lock_until(nuclei::time::Instant::now() + crate::plugin::store::LEASE_WAIT)
        .await?;
    release_documents_pack_spec_with_guard(guard, writer.home(), access, spec).await
}

struct LockedDocumentsFilesRelease {
    plugins: Vec<InstalledPackPlugin>,
    dependency_plugins: Vec<Vec<InstalledPackPlugin>>,
    plugin_bytes: Vec<String>,
    assets: Vec<String>,
    retained: Vec<RetainedAssets>,
    digests: BTreeSet<String>,
}

fn release_documents_node_locked(
    guard: &StoreGuard,
    home: &Path,
    node: &ReleasedPackSpec,
    forgotten_records: &mut Vec<HomePackInstall>,
    candidates: &mut BTreeSet<String>,
    digests: &mut BTreeSet<String>,
) -> Result<Vec<InstalledPackPlugin>> {
    digests.extend(node.digests.iter().cloned());
    let released = match super::read_home_install(home, &node.pack)? {
        Some(record) if record.has_documents && node.digests.contains(&record.digest) => {
            let mut to_release = node.plugins.clone();
            for plugin in &record.plugins {
                if !to_release.iter().any(|existing| {
                    existing.name == plugin.name && existing.digest == plugin.digest
                }) {
                    to_release.push(plugin.clone());
                }
            }
            candidates.extend(to_release.iter().map(|plugin| plugin.digest.clone()));
            let released = super::plugin_lifecycle::release_plugin_records_locked(
                guard,
                home,
                &node.pack,
                &to_release,
            )?;
            super::forget_home_install(home, &node.pack)?;
            if !record.digest.is_empty() {
                digests.insert(record.digest.clone());
            }
            forgotten_records.push(record);
            released
        }
        Some(_) => Vec::new(),
        None => {
            candidates.extend(node.plugins.iter().map(|plugin| plugin.digest.clone()));
            super::plugin_lifecycle::release_plugin_records_locked(
                guard,
                home,
                &node.pack,
                &node.plugins,
            )?
        }
    };
    Ok(released)
}

fn release_documents_subtree_locked(
    guard: &StoreGuard,
    home: &Path,
    node: &ReleasedPackSpec,
    forgotten_records: &mut Vec<HomePackInstall>,
    candidates: &mut BTreeSet<String>,
    digests: &mut BTreeSet<String>,
) -> Result<Vec<InstalledPackPlugin>> {
    let mut released =
        release_documents_node_locked(guard, home, node, forgotten_records, candidates, digests)?;
    for dependency in &node.dependencies {
        released.extend(release_documents_subtree_locked(
            guard,
            home,
            dependency,
            forgotten_records,
            candidates,
            digests,
        )?);
    }
    Ok(released)
}

fn release_documents_pack_files_locked(
    guard: &StoreGuard,
    home: &Path,
    spec: &ReleasedPackSpec,
) -> Result<LockedDocumentsFilesRelease> {
    guard.for_home(home)?;
    spec.validate()?;
    let mut forgotten_records = Vec::new();
    let mut candidates = BTreeSet::new();
    let mut digests = BTreeSet::new();
    let plugins = release_documents_node_locked(
        guard,
        home,
        spec,
        &mut forgotten_records,
        &mut candidates,
        &mut digests,
    )?;
    let dependency_plugins = spec
        .dependencies
        .iter()
        .map(|dependency| {
            release_documents_subtree_locked(
                guard,
                home,
                dependency,
                &mut forgotten_records,
                &mut candidates,
                &mut digests,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let plugin_bytes =
        crate::plugin::store::release_unreferenced_bytes_locked(guard, home, &candidates)?;
    let (assets, retained) = release_documents_caches(home, &forgotten_records)?;
    Ok(LockedDocumentsFilesRelease {
        plugins,
        dependency_plugins,
        plugin_bytes,
        assets,
        retained,
        digests,
    })
}

/// [`release_documents_pack_spec`] under a caller-held [`StoreGuard`], keeping
/// all filesystem work off Tokio worker threads.
pub async fn release_documents_pack_spec_with_guard(
    guard: StoreGuard,
    home: &Path,
    access: Option<&ConfigAccess>,
    spec: &ReleasedPackSpec,
) -> Result<DocumentsRelease> {
    let home_owned = home.to_owned();
    let spec_owned = spec.clone();
    let (guard, files) = nuclei::task::spawn_blocking(move || {
        let files = release_documents_pack_files_locked(&guard, &home_owned, &spec_owned)?;
        Ok::<_, anyhow::Error>((guard, files))
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("documents pack release task failed: {error}"))??;
    let archives = release_archives(home, access, &files.digests).await?;
    drop(guard);
    Ok(DocumentsRelease {
        plugins: files.plugins,
        dependency_plugins: files.dependency_plugins,
        plugin_bytes: files.plugin_bytes,
        archives,
        assets: files.assets,
        retained: files.retained,
    })
}
