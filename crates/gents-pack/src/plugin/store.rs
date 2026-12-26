use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_protocol::job::PluginDataDeclaration;
use serde::{Deserialize, Serialize};

use gents_documents::plugin_coordinate::checked_component;

mod lease;
mod read;
mod write;
pub use lease::{next_attempt, retry, wait_for_lease, LEASE_WAIT};
pub use read::{ReadOutcome, StoreAbsent, StoreReadIdentity, StoreReadPin};

/// Who writes the plugin store, and so where it may create it: a runtime
/// writes only into the home it pinned when it started
/// ([`StoreReadPin::try_exclusive`]); an offline writer names its home on
/// each call and may initialize a new one.
#[derive(Debug, Clone)]
pub enum StoreWriter {
    Offline(PathBuf),
    Runtime(StoreReadPin),
}

impl StoreWriter {
    pub fn home(&self) -> &Path {
        match self {
            Self::Offline(home) => home,
            Self::Runtime(pin) => pin.home(),
        }
    }

    /// The exclusive writer lease, without blocking.
    pub fn try_lock(&self) -> Result<StoreGuard> {
        self.try_lock_typed().map_err(Into::into)
    }

    fn try_lock_typed(&self) -> std::result::Result<StoreGuard, PublishedPluginReadError> {
        match self {
            Self::Offline(home) => write::try_lock_offline(home),
            Self::Runtime(pin) => pin.try_exclusive(),
        }
    }
}

fn plugins_root(home: &Path) -> PathBuf {
    home.join(gents_store::local::home::PLUGINS_DIR_NAME)
}

fn lock_path(home: &Path) -> PathBuf {
    plugins_root(home).join(".store.lock")
}

fn store_dir(home: &Path) -> PathBuf {
    plugins_root(home).join("store")
}

fn installed_dir(home: &Path) -> PathBuf {
    plugins_root(home).join("installed")
}

fn store_path(home: &Path, digest_hex: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        digest_hex.len() == 64 && digest_hex.chars().all(|c| c.is_ascii_hexdigit()),
        "invalid plugin digest {digest_hex:?}: expected 64 hex characters"
    );
    Ok(store_dir(home).join(format!("{digest_hex}.afb")))
}

/// Where the bytes of an installed plugin live, for a caller that names
/// the artifact to the desktop (a ux plugin produced by it) without
/// reading it here.
pub fn artifact_path(home: &Path, digest_hex: &str) -> Result<PathBuf> {
    store_path(home, digest_hex)
}

fn record_path(home: &Path, namespace: &str, name: &str) -> Result<PathBuf> {
    checked_component("namespace", namespace)?;
    checked_component("name", name)?;
    Ok(installed_dir(home)
        .join(namespace)
        .join(format!("{name}.json")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPlugin {
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub digest: String,
    pub language: String,
    pub declaration: crate::pack::PackPlugin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted: Option<crate::plugin::Manifold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pack_coordinate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pack_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_binding: Option<super::model_binding::ModelBinding>,
    /// Each collection of `declaration.data` and the field sets of its
    /// `@index(unique: true)` declarations in the pack's own SDL, computed at
    /// install so a call never reads SDL.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub data_unique_keys: std::collections::BTreeMap<String, Vec<Vec<String>>>,
    /// Each collection of `declaration.data` and its field names in the pack's
    /// own SDL, from the same install-time parse as `data_unique_keys`; a
    /// write to a collection absent here is refused.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub data_collection_fields: std::collections::BTreeMap<String, Vec<String>>,
    /// Each collection of `declaration.data` that the pack declares alone in
    /// one schema file, with that file's exact SDL. A client-signed write
    /// signs its document graph against this trusted schema; a collection
    /// absent here can only be written natively by the runtime.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub data_collection_schemas: std::collections::BTreeMap<String, String>,
    /// The Gents release the owning pack's manifest declares it was built
    /// for; absent counts as `core_packs::Release::BASELINE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gents_version: Option<crate::pack::core_packs::Release>,
    /// Concrete install-time variable values bound for this plugin's network
    /// grant and managed service arguments, keeping `declaration` equal to the
    /// owning pack archive.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub install_variables: std::collections::BTreeMap<String, String>,
}

/// A plugin's data grant: the manifest's `data` declaration, the field names
/// of each declared collection in the pack's own SDL, and the field sets of
/// each collection's unique indexes (`InstalledPlugin.data_unique_keys`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginData {
    pub declaration: PluginDataDeclaration,
    pub collection_fields: BTreeMap<String, Vec<String>>,
    pub unique_keys: BTreeMap<String, Vec<Vec<String>>>,
}

impl InstalledPlugin {
    /// The data grant this record carries, or `None` when the plugin declares
    /// no data.
    pub fn data_grant(&self) -> Option<PluginData> {
        self.declaration.data.clone().map(|declaration| PluginData {
            declaration,
            collection_fields: self.data_collection_fields.clone(),
            unique_keys: self.data_unique_keys.clone(),
        })
    }

    /// Refuses to run this plugin when this runtime does not load the Gents
    /// release its pack was built for.
    pub fn check_interface(
        &self,
    ) -> std::result::Result<(), crate::pack::core_packs::InstalledInterfaceError> {
        let plugin = format!("{}/{}", self.namespace, self.name);
        let pack = self
            .owner_pack_coordinate
            .clone()
            .unwrap_or_else(|| plugin.clone());
        crate::pack::core_packs::check_installed_interface(
            &plugin,
            &pack,
            &crate::pack::core_packs::runtime_release(),
            self.gents_version.as_ref(),
        )
    }

    pub fn ceiling(&self) -> crate::plugin::Manifold {
        self.granted
            .clone()
            .unwrap_or_else(crate::plugin::Manifold::sealed)
    }
}

pub fn check_plugin_ownership(
    home: &Path,
    namespace: &str,
    name: &str,
    pack_coordinate: &str,
) -> Result<()> {
    let existing = match read_record(home, namespace, name) {
        Ok(existing) => existing,
        Err(error) if is_not_found(&error) => return Ok(()),
        Err(error) => return Err(error).context("reading existing plugin ownership"),
    };
    match existing.owner_pack_coordinate {
        Some(owner) if owner != pack_coordinate => Err(anyhow::anyhow!(
            "{namespace}/{name} is already installed by pack {owner}; installing it from {pack_coordinate} \
             would overwrite that pack's plugin. Remove {owner} first, or install it again to replace its own plugin."
        )),
        _ => Ok(()),
    }
}

/// External premise: a missing record file reaches here only as a
/// `std::io::Error` of kind `NotFound` in the erased chain.
pub fn is_not_found(error: &anyhow::Error) -> bool {
    gents_protocol::error_chain::find_map_source(error.as_ref(), |cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .filter(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
    .is_some()
}

pub fn owns_plugin_record(
    home: &Path,
    namespace: &str,
    name: &str,
    pack_coordinate: &str,
    digest: &str,
) -> bool {
    read_record(home, namespace, name).is_ok_and(|record| {
        match record.owner_pack_coordinate.as_deref() {
            Some(owner) => owner == pack_coordinate,
            None => record.digest == digest,
        }
    })
}

pub fn remove_record_if_owned(
    writer: &StoreWriter,
    namespace: &str,
    name: &str,
    pack_coordinate: &str,
    digest: &str,
) -> Result<bool> {
    let guard = writer.try_lock()?;
    remove_record_if_owned_locked(
        &guard,
        writer.home(),
        namespace,
        name,
        pack_coordinate,
        digest,
    )
}

pub(crate) fn remove_record_if_owned_locked(
    guard: &StoreGuard,
    home: &Path,
    namespace: &str,
    name: &str,
    pack_coordinate: &str,
    digest: &str,
) -> Result<bool> {
    guard.for_home(home)?;
    let record = match read_record(home, namespace, name) {
        Ok(record) => record,
        Err(error) if is_not_found(&error) => return Ok(false),
        Err(error) => return Err(error).context("reading plugin ownership before removal"),
    };
    let owned = match record.owner_pack_coordinate.as_deref() {
        Some(owner) => owner == pack_coordinate && record.digest == digest,
        None => record.digest == digest,
    };
    if !owned {
        return Ok(false);
    }
    let path = record_path(home, namespace, name)?;
    std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    Ok(true)
}

pub fn grant_on_install(
    home: &Path,
    namespace: &str,
    plugin: &crate::pack::PackPlugin,
    consent: bool,
) -> Result<Option<crate::plugin::Manifold>, super::authority::GrantError> {
    grant_on_install_with_variables(home, namespace, plugin, &BTreeMap::new(), consent)
}

pub fn grant_on_install_with_variables(
    home: &Path,
    namespace: &str,
    plugin: &crate::pack::PackPlugin,
    variables: &BTreeMap<String, String>,
    consent: bool,
) -> Result<Option<crate::plugin::Manifold>, super::authority::GrantError> {
    let previous = match read_record(home, namespace, &plugin.name) {
        Ok(record) => Some(record),
        Err(error) if is_not_found(&error) => None,
        Err(error) => return Err(error.context("reading the existing plugin grant").into()),
    };
    let previous_limits = previous
        .as_ref()
        .filter(|record| record.granted.is_some())
        .and_then(|record| record.declaration.limits.as_ref());
    if !super::authority::limits_consented(plugin.limits.as_ref(), previous_limits, consent) {
        return Err(super::authority::GrantError::Ungranted {
            plugin: plugin.name.clone(),
            asks: "increased resource limits".into(),
        });
    }
    let previous_ceiling = previous.as_ref().map(InstalledPlugin::ceiling);
    let granted = super::authority::grant_for_with_variables(
        plugin,
        variables,
        previous_ceiling.as_ref(),
        consent,
    )?;
    super::check_fs_roots_outside_home(&granted, home)?;
    Ok((granted != super::Manifold::sealed() || plugin.limits.is_some()).then_some(granted))
}

pub fn store_bytes(home: &Path, digest_hex: &str, bytes: &[u8]) -> Result<()> {
    store_bytes_from_path(home, digest_hex, None, bytes)
}

pub(crate) fn store_bytes_from_path(
    home: &Path,
    digest_hex: &str,
    source: Option<&Path>,
    bytes: &[u8],
) -> Result<()> {
    let path = store_path(home, digest_hex)?;
    bootstrap_store(home)?;
    let dir = store_dir(home);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    if crate::pack::materialize::path_matches_bytes(&path, bytes) {
        return Ok(());
    }
    if let Some(src) = source {
        if crate::pack::materialize::path_matches_bytes(src, bytes) {
            match std::fs::hard_link(src, &path) {
                Ok(()) => {
                    #[cfg(unix)]
                    let _ = std::fs::File::open(&dir).and_then(|dir| dir.sync_all());
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
                Err(_) => {}
            }
        }
    }
    crate::pack::registry::stage_and_persist(&dir, &path, bytes)
}

pub fn content_digest_hex(bytes: &[u8]) -> String {
    gents_protocol::digest::sha256_hex(bytes)
}

impl InstalledPlugin {
    /// The facts the node's plugin delete-source projection reads from an
    /// installed record.
    pub(crate) fn projected(&self) -> gents_store::local::ProjectedPlugin {
        gents_store::local::ProjectedPlugin {
            coordinate: format!("{}/{}", self.namespace, self.name),
            digest: self.digest.clone(),
            deletes: self
                .declaration
                .data
                .as_ref()
                .is_some_and(|data| data.ops.iter().any(|op| op == "delete")),
        }
    }
}

pub fn projected_plugins(records: &[InstalledPlugin]) -> Vec<gents_store::local::ProjectedPlugin> {
    records.iter().map(InstalledPlugin::projected).collect()
}

pub fn read_bytes(home: &Path, digest_hex: &str) -> Result<Vec<u8>> {
    let path = store_path(home, digest_hex)?;
    std::fs::read(&path)
        .with_context(|| format!("reading the installed plugin bytes at {}", path.display()))
}

pub struct StoreGuard {
    home: PathBuf,
    pinned: Option<std::sync::Arc<read::PinnedHome>>,
    _lock: gents_store::local::file_lock::FileLock,
}

impl StoreGuard {
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Prevents a held lock for one home from authorizing mutations in
    /// another: a runtime writer's guard admits only the home it pinned.
    pub fn for_home(&self, home: &Path) -> Result<()> {
        if let Some(pinned) = &self.pinned {
            return match pinned.at(home)? {
                (true, true) => Ok(()),
                (present, _) => Err(anyhow::Error::from(PublishedPluginReadError::from(
                    if present {
                        StoreAbsent::Replaced
                    } else {
                        StoreAbsent::Missing
                    },
                ))
                .context(format!(
                    "the plugin store lock in use belongs to the home pinned at {}, not {}",
                    self.home.display(),
                    home.display()
                ))),
            };
        }
        anyhow::ensure!(
            self.home.as_path() == home,
            "the plugin store lock in use belongs to {}, not {}",
            self.home.display(),
            home.display()
        );
        Ok(())
    }
}

/// The blocking writer lease: an installer's exclusive lock, held until the
/// guard drops.
pub fn lock_store(home: &Path) -> Result<StoreGuard> {
    bootstrap_store(home)?;
    let path = lock_path(home);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let lock = gents_store::local::file_lock::FileLock::exclusive(file)
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(StoreGuard {
        home: home.to_owned(),
        pinned: None,
        _lock: lock,
    })
}

/// Creates the store directory and its lock file, and nothing else. Node
/// start and installers are the only callers: a read never creates the store,
/// so a reader of a removed home cannot recreate it.
pub fn bootstrap_store(home: &Path) -> std::result::Result<(), PublishedPluginReadError> {
    std::fs::create_dir_all(plugins_root(home))
        .map_err(|error| PublishedPluginReadError::Read(error.into()))?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(home))
        .map_err(|error| PublishedPluginReadError::Read(error.into()))?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum PublishedPluginReadError {
    #[error("plugin store is busy; retry this pack operation")]
    Busy,
    #[error(fmt = gents_protocol::error_chain::held)]
    Absent(#[source] StoreAbsent),
    #[error("reading the published plugin store")]
    Read(#[source] anyhow::Error),
}

impl From<StoreAbsent> for PublishedPluginReadError {
    fn from(absent: StoreAbsent) -> Self {
        Self::Absent(absent)
    }
}

impl PublishedPluginReadError {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Busy)
    }

    /// What the refused read observed; `None` when it could not observe the
    /// store at all.
    pub fn outcome(&self) -> Option<ReadOutcome> {
        match self {
            Self::Busy => Some(ReadOutcome::Busy),
            Self::Absent(StoreAbsent::Missing) => Some(ReadOutcome::Missing),
            Self::Absent(StoreAbsent::Replaced) => Some(ReadOutcome::Replaced),
            Self::Read(_) => None,
        }
    }

    pub fn error_chain_is_busy(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            cause.downcast_ref::<Self>().filter(|read| read.is_busy())
        })
        .is_some()
    }
}

/// Async mutation owners use a nonblocking lock attempt to avoid parking a Tokio worker.
pub fn try_lock_store(home: &Path) -> Result<StoreGuard> {
    write::try_lock_offline(home).map_err(Into::into)
}

/// A read of the published store. It never creates the store: a home whose
/// store was never bootstrapped, or was removed, is [`StoreAbsent`].
pub fn try_lock_store_shared(
    home: &Path,
) -> std::result::Result<StoreGuard, PublishedPluginReadError> {
    StoreReadIdentity::capture(home)?.try_shared()
}

/// The guard keeps the plugin record and its pack provenance in one published observation.
pub fn read_published_record(
    home: &Path,
    namespace: &str,
    name: &str,
) -> std::result::Result<(InstalledPlugin, StoreGuard), PublishedPluginReadError> {
    let guard = try_lock_store_shared(home)?;
    let record = read_record(home, namespace, name).map_err(PublishedPluginReadError::Read)?;
    Ok((record, guard))
}

/// [`read_published_record`] through a runtime's pinned store identity.
pub fn read_pinned_record(
    pin: &StoreReadPin,
    namespace: &str,
    name: &str,
) -> std::result::Result<(InstalledPlugin, StoreGuard), PublishedPluginReadError> {
    let guard = pin.try_shared()?;
    let record =
        read_record(guard.home(), namespace, name).map_err(PublishedPluginReadError::Read)?;
    Ok((record, guard))
}

pub fn release_unreferenced_bytes(
    writer: &StoreWriter,
    digests: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let lock = writer.try_lock()?;
    release_unreferenced_bytes_locked(&lock, writer.home(), digests)
}

pub fn release_unreferenced_bytes_locked(
    guard: &StoreGuard,
    home: &Path,
    digests: &BTreeSet<String>,
) -> Result<Vec<String>> {
    guard.for_home(home)?;
    if digests.is_empty() {
        return Ok(Vec::new());
    }
    let referenced: BTreeSet<String> = list_records(home)?
        .into_iter()
        .map(|record| record.digest)
        .collect();
    let mut released = Vec::new();
    for digest in digests {
        if referenced.contains(digest) {
            continue;
        }
        let hex = digest
            .strip_prefix("sha256:")
            .with_context(|| format!("plugin byte digest {digest:?} has no sha256: prefix"))?;
        let path = store_path(home, hex)?;
        match std::fs::remove_file(&path) {
            Ok(()) => released.push(digest.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()))
            }
        }
    }
    released.sort();
    Ok(released)
}

pub fn write_record(home: &Path, record: &InstalledPlugin) -> Result<()> {
    let path = record_path(home, &record.namespace, &record.name)?;
    bootstrap_store(home)?;
    let parent = path
        .parent()
        .context("installed-plugin record has no parent")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let bytes =
        serde_json::to_vec_pretty(record).context("encoding the installed-plugin record")?;
    // Readers take no lock: each write stages a temporary file and renames
    // it into place, so a reader only ever observes a complete record.
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("staging a plugin record in {}", parent.display()))?;
    std::io::Write::write_all(&mut staged, &bytes).context("writing the staged record")?;
    staged
        .persist(&path)
        .map_err(|error| error.error)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub fn read_record(home: &Path, namespace: &str, name: &str) -> Result<InstalledPlugin> {
    let path = record_path(home, namespace, name)?;
    let bytes = std::fs::read(&path).with_context(|| {
        format!(
            "{namespace}/{name} has no installed-plugin record at {}",
            path.display()
        )
    })?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

pub fn remove_record_locked(
    guard: &StoreGuard,
    home: &Path,
    namespace: &str,
    name: &str,
) -> Result<InstalledPlugin> {
    guard.for_home(home)?;
    remove_record(home, namespace, name)
}

pub fn remove_record(home: &Path, namespace: &str, name: &str) -> Result<InstalledPlugin> {
    let record = read_record(home, namespace, name)?;
    let path = record_path(home, namespace, name)?;
    std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    Ok(record)
}

pub fn list_records(home: &Path) -> Result<Vec<InstalledPlugin>> {
    let root = installed_dir(home);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for namespace_entry in
        std::fs::read_dir(&root).with_context(|| format!("reading {}", root.display()))?
    {
        let namespace_path = namespace_entry?.path();
        if !namespace_path.is_dir() {
            continue;
        }
        for record_entry in std::fs::read_dir(&namespace_path)
            .with_context(|| format!("reading {}", namespace_path.display()))?
        {
            let path = record_entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            records.push(
                serde_json::from_slice::<InstalledPlugin>(&bytes)
                    .with_context(|| format!("parsing {}", path.display()))?,
            );
        }
    }
    records.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(records)
}

pub fn bound_to_profile(home: &Path, node_did: &str, profile_id: &str) -> Result<Vec<String>> {
    Ok(list_records(home)?
        .into_iter()
        .filter(|record| {
            record.model_binding.as_ref().is_some_and(|binding| {
                binding.node_did == node_did && binding.profile_id == profile_id
            })
        })
        .map(|record| format!("{}/{}", record.namespace, record.name))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coordinate_that_would_escape_the_plugins_directory_is_refused() {
        let home = Path::new("/tmp/plugin-store-test");
        for (namespace, name) in [
            ("../../etc", "passwd"),
            ("gents", "../../../escape"),
            ("..", "x"),
            ("", "x"),
            ("gents", ""),
            ("ge/nts", "x"),
        ] {
            record_path(home, namespace, name)
                .expect_err(&format!("{namespace:?}/{name:?} must be refused"));
        }
        record_path(home, "gents", "format_check").expect("an ordinary coordinate is fine");
    }

    #[test]
    fn a_digest_that_is_not_a_digest_is_refused() {
        let home = Path::new("/tmp/plugin-store-test");
        for digest in ["../escape", "", "zz", &"f".repeat(63), &"g".repeat(64)] {
            store_path(home, digest).expect_err(&format!("{digest:?} must be refused"));
        }
        store_path(home, &"a".repeat(64)).expect("a real digest is fine");
    }

    fn sample_record(
        namespace: &str,
        name: &str,
        owner_pack_coordinate: Option<&str>,
    ) -> InstalledPlugin {
        InstalledPlugin {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            version: "1.0.0".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            language: "rust".into(),
            declaration: crate::pack::PackPlugin {
                name: name.to_owned(),
                description: "test".into(),
                artifact: format!("plugins/{name}.afb"),
                source: None,
                language: "rust".into(),
                input_schema: serde_json::json!({"type": "object"}),
                manifold: None,
                instructions: None,
                bind_dir: None,
                limits: None,
                model_slot: None,
                service: None,
                ..Default::default()
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: owner_pack_coordinate.map(str::to_owned),
            owner_pack_digest: owner_pack_coordinate.map(|_| "sha256:pack".to_owned()),
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        }
    }

    #[test]
    fn raised_limits_are_a_typed_refusal() {
        let home = tempfile::tempdir().unwrap();
        let mut plugin = sample_record("acme", "echo", None).declaration;
        plugin.limits = Some(crate::pack::PluginLimits {
            memory_mib: Some(1536),
            ..Default::default()
        });
        let error = grant_on_install(home.path(), "acme", &plugin, false).unwrap_err();
        let super::super::authority::GrantError::Ungranted { asks, .. } = &error else {
            panic!("{error:#}")
        };
        assert_eq!(asks, "increased resource limits");
        assert_eq!(
            error.to_string(),
            "plugin echo asks for increased resource limits; install it with --grant-authority to allow that"
        );
    }

    #[test]
    fn ownership_refuses_a_different_pack_coordinate() {
        let home = tempfile::tempdir().unwrap();
        write_record(
            home.path(),
            &sample_record("acme", "echo", Some("acme/widget")),
        )
        .unwrap();

        let error = check_plugin_ownership(home.path(), "acme", "echo", "acme/gadget").unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("acme/widget"), "{message}");
        assert!(message.contains("acme/gadget"), "{message}");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Record {
        Absent,
        Unreadable,
        OwnedByClaimant,
        OwnedByAnother,
        UnownedSameArtifact,
        UnownedOtherArtifact,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Admission {
        Allowed,
        Refused,
        Unreadable,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Removal {
        Removed,
        Kept,
        Unreadable,
    }

    #[test]
    fn plugin_ownership_conforms_to_the_model() {
        use gents_lean_vocab::families::pack_plugin_ownership_verdict as family;

        let claimant = "acme/widget";
        let artifact = format!("sha256:{}", "a".repeat(64));
        let unreadable = |error: &anyhow::Error| {
            gents_protocol::error_chain::find_source::<serde_json::Error>(error.as_ref()).is_some()
        };
        family::replay::<Admission, Record, Removal>(|input| {
            let home = tempfile::tempdir().unwrap();
            let path = record_path(home.path(), "acme", "echo").unwrap();
            let record = match input.record {
                Record::Absent | Record::Unreadable => None,
                Record::OwnedByClaimant => Some(sample_record("acme", "echo", Some(claimant))),
                Record::OwnedByAnother => Some(sample_record("acme", "echo", Some("acme/gadget"))),
                Record::UnownedSameArtifact => Some(sample_record("acme", "echo", None)),
                Record::UnownedOtherArtifact => Some(InstalledPlugin {
                    digest: format!("sha256:{}", "b".repeat(64)),
                    ..sample_record("acme", "echo", None)
                }),
            };
            if let Some(record) = &record {
                write_record(home.path(), record).unwrap();
            }
            if input.record == Record::Unreadable {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"{not-json").unwrap();
            }
            let before = std::fs::read(&path).ok();

            let admission = match check_plugin_ownership(home.path(), "acme", "echo", claimant) {
                Ok(()) => Admission::Allowed,
                Err(error) if unreadable(&error) => Admission::Unreadable,
                Err(_) => Admission::Refused,
            };
            let owns = owns_plugin_record(home.path(), "acme", "echo", claimant, &artifact);
            assert_eq!(std::fs::read(&path).ok(), before, "asking changes nothing");

            let removal = match remove_record_if_owned(
                &StoreWriter::Offline(home.path().to_owned()),
                "acme",
                "echo",
                claimant,
                &artifact,
            ) {
                Ok(true) => Removal::Removed,
                Ok(false) => Removal::Kept,
                Err(error) if unreadable(&error) => Removal::Unreadable,
                Err(error) => panic!("{error:#}"),
            };
            let after = std::fs::read(&path).ok();
            if removal != Removal::Removed {
                assert_eq!(after, before, "a record that is not removed is untouched");
            }
            family::Verdict {
                admission,
                owns,
                removal,
                remains: after.is_some(),
            }
        });
    }

    #[test]
    fn releasing_plugin_bytes_conforms_to_the_model() {
        use gents_lean_vocab::families::pack_plugin_bytes_release as family;

        let digest = |letter: &String| format!("sha256:{}", letter.repeat(64));
        family::replay(|input| {
            let home = tempfile::tempdir().unwrap();
            for letter in &input.stored {
                store_bytes(home.path(), &letter.repeat(64), letter.as_bytes()).unwrap();
            }
            for (index, letter) in input.referenced.iter().enumerate() {
                write_record(
                    home.path(),
                    &InstalledPlugin {
                        digest: digest(letter),
                        ..sample_record("acme", &format!("plugin_{index}"), Some("acme/widget"))
                    },
                )
                .unwrap();
            }
            let candidates: BTreeSet<String> = input.candidates.iter().map(digest).collect();
            let released = release_unreferenced_bytes(
                &StoreWriter::Offline(home.path().to_owned()),
                &candidates,
            )
            .unwrap();
            let mut remaining: Vec<String> = input
                .stored
                .iter()
                .filter(|letter| read_bytes(home.path(), &letter.repeat(64)).is_ok())
                .cloned()
                .collect();
            remaining.sort();
            family::BytesResult {
                released: released
                    .iter()
                    .map(|digest| digest["sha256:".len().."sha256:".len() + 1].to_owned())
                    .collect(),
                remaining,
            }
        });
    }
    #[cfg(unix)]
    #[test]
    fn store_bytes_from_path_hardlinks_unpacked_artifact_and_survives_unpacked_removal() {
        use std::os::unix::fs::MetadataExt;

        let (_guard, fixture_dir) =
            crate::test_support::fixture_pack_copy("assets_fixture", &serde_json::json!({}));
        let (bytes, _) = crate::pack::archive::pack_dir(&fixture_dir).unwrap();
        let home = tempfile::tempdir().unwrap();
        let pack_store = crate::pack::store::PackStore::new(home.path());
        let stored = pack_store.import(bytes.as_slice(), None).unwrap();
        let archive = pack_store.open(&stored.header.digest).unwrap();
        let (cached_root, _lease) =
            crate::pack::materialize::cached(home.path(), &archive).unwrap();

        let asset_rel = "README.md";
        let artifact_bytes = archive.asset(asset_rel).unwrap();
        let digest_hex = content_digest_hex(artifact_bytes);
        let unpacked_path = crate::pack::store::PackStore::unpacked_asset_path_in_home(
            home.path(),
            &stored.header.digest,
            asset_rel,
        )
        .expect("unpacked asset path");
        store_bytes_from_path(
            home.path(),
            &digest_hex,
            Some(unpacked_path.as_path()),
            artifact_bytes,
        )
        .unwrap();

        let stored_path = artifact_path(home.path(), &digest_hex).unwrap();
        let unpacked_meta = std::fs::metadata(&unpacked_path).unwrap();
        let cached_meta = std::fs::metadata(cached_root.join(asset_rel)).unwrap();
        let plugin_meta = std::fs::metadata(&stored_path).unwrap();
        assert_eq!(
            (plugin_meta.dev(), plugin_meta.ino()),
            (unpacked_meta.dev(), unpacked_meta.ino())
        );
        assert_eq!(
            (cached_meta.dev(), cached_meta.ino()),
            (unpacked_meta.dev(), unpacked_meta.ino())
        );

        std::fs::remove_file(&unpacked_path).unwrap();
        assert_eq!(
            read_bytes(home.path(), &digest_hex).unwrap(),
            artifact_bytes
        );
    }
}

#[cfg(test)]
#[path = "store_guard_tests.rs"]
mod store_guard_tests;

#[cfg(test)]
mod published_read_conformance {
    use super::*;

    #[test]
    fn a_staged_publication_defers_the_published_read_as_lean_models() {
        gents_lean_vocab::families::plugin_job_published_read_deferral::replay(|i| {
            let home = tempfile::tempdir().expect("plugin home");
            let _stage = i
                .publication_in_progress
                .then(|| try_lock_store(home.path()).expect("stage lock"));
            let result = read_published_record(home.path(), "fixture", "absent");
            gents_lean_vocab::families::plugin_job_published_read_deferral::PublishedReadOutput {
                deferred: matches!(result, Err(PublishedPluginReadError::Busy)),
            }
        });
    }
}
