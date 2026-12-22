use futures::future::BoxFuture;
use gents_documents::{
    read_desired_state_record_in_txn, read_desired_state_record_scoped_in_txn,
    write_tools_document_for_tenant_in_txn, Tools,
};
use gents_store::collection::Collection;
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, TransactionFailure, TransactionFinalityError,
};
use serde_json::Value;
use std::collections::BTreeMap;

use super::{read_record, InstalledPackPlugin, PackIdentity};

#[derive(Debug, thiserror::Error)]
pub enum PinMigrationError {
    #[error("pin migration needs an installed pack to replace")]
    PreviousInstallationMissing,
    #[error("the installed pack changed after the pin moves were prepared")]
    InstallationChanged,
    #[error("Tools {0:?} was named more than once")]
    Duplicate(String),
    #[error("Tools {0:?} is missing or the installer cannot read it")]
    ToolsMissing(String),
    #[error("Tools {0:?} has no exact pin to a replaced plugin from this pack")]
    MatchingPinMissing(String),
    #[error("Tools {0:?} changed after the pin moves were prepared")]
    ToolsChanged(String),
    #[error("the reviewed pack documents conflict with the requested pin moves for Tools {0:?}")]
    ReviewedPinsConflict(String),
    #[error("Tools {tools:?} pins {plugin} to {pin}, which this install does not move; publishing beside it would change what the pin selects")]
    PinSurvives {
        tools: String,
        plugin: String,
        pin: String,
    },
    #[error("the installer may not write Tools {tools:?}")]
    WriteRefused {
        tools: String,
        #[source]
        source: gents_documents::ToolsWriteError,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Read(#[from] anyhow::Error),
    #[error("could not decode Tools {id:?}")]
    Decode {
        id: String,
        #[source]
        source: serde_json::Error,
    },
    #[error(transparent)]
    Write(#[from] gents_documents::ToolsWriteError),
}

/// Why a publication that observed pins published nothing (Lean
/// `PackPinMigration.publication`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinRefusal {
    /// A staged pin's Tools document or the previous installation is no
    /// longer what the install prepared: the publication aborted.
    BeforeChanged,
    /// The signer may not write a Tools document whose pin was staged: the
    /// publication aborted.
    WriteRefused,
    /// A pin the install does not move names a digest it replaces: the
    /// publication conflicted.
    PinSurvives,
}

impl PinMigrationError {
    /// The refusal of a pin publication that `error`'s chain carries; an
    /// error that decided nothing about the pins is `None`.
    pub fn refusal_in(error: &(dyn std::error::Error + 'static)) -> Option<PinRefusal> {
        match gents_protocol::error_chain::find_source::<Self>(error)? {
            Self::PreviousInstallationMissing
            | Self::InstallationChanged
            | Self::ToolsMissing(_)
            | Self::MatchingPinMissing(_)
            | Self::ToolsChanged(_)
            | Self::ReviewedPinsConflict(_) => Some(PinRefusal::BeforeChanged),
            Self::WriteRefused { .. } => Some(PinRefusal::WriteRefused),
            Self::PinSurvives { .. } => Some(PinRefusal::PinSurvives),
            Self::Duplicate(_) | Self::Read(_) | Self::Decode { .. } | Self::Write(_) => None,
        }
    }
}

impl From<ConfigClientError> for PinMigrationError {
    fn from(error: ConfigClientError) -> Self {
        Self::Read(error.into())
    }
}

impl TransactionFailure for PinMigrationError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Read(error) => error.config_client_error(),
            Self::Write(error) | Self::WriteRefused { source: error, .. } => {
                error.config_client_error()
            }
            _ => None,
        }
    }
}

/// The pin moves an install prepared and every pin it found that names a
/// digest the install replaces, with the previous installation and the before
/// value of each Tools document it will write. The publishing transaction
/// compares all of it again (Lean `PackPinMigration.publication`).
#[derive(Debug, Clone)]
pub struct PinPlan {
    coordinate: String,
    next: Vec<InstalledPackPlugin>,
    installation: Option<PreviousInstallation>,
    edits: Vec<PinEdit>,
    found: Vec<FoundPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct PreviousInstallation {
    doc_id: String,
    digest: String,
    plugins: Vec<InstalledPackPlugin>,
}

impl PreviousInstallation {
    async fn read_optional(
        txn: &ConfigApplyTxn<'_>,
        owner: &str,
        coordinate: &str,
    ) -> Result<Option<Self>, PinMigrationError> {
        let record = read_record(txn, owner, coordinate).await?;
        Ok(match (record.doc_id, record.digest) {
            (Some(doc_id), Some(digest)) => Some(Self {
                doc_id,
                digest,
                plugins: record.plugins,
            }),
            _ => None,
        })
    }

    fn digest_of(&self, plugin: &str) -> Option<&str> {
        let (_, name) = plugin.split_once('/')?;
        self.plugins
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.digest.as_str())
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct PinEdit {
    doc_id: String,
    before: Value,
    #[serde(skip)]
    after: Tools,
    expected_pins: Vec<(String, String)>,
}

/// One pin the plan found that names a digest other than the one the install
/// publishes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FoundPin {
    pub tools: String,
    pub plugin: String,
    pub pin: String,
    pub observation: PinObservation,
}

/// What a Tools document's selection of a replaced plugin pins (Lean
/// `PackPinMigration.Pin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pin {
    Unpinned,
    Previous,
    Different,
}

/// Whether an install stages the move of one pin (Lean
/// `PackPinMigration.stage`).
pub fn move_pin(named: bool, replacing: bool, pin: Pin) -> bool {
    named && replacing && pin == Pin::Previous
}

/// Whether a first install with no prior `PackInstallation` stages the move of
/// a dangling pin whose digest is not installed in the local plugin home (Lean
/// `PackPinMigration.stageDangling`).
pub fn move_dangling_pin(
    named: bool,
    has_prior_installation: bool,
    pin_installed: bool,
    differs: bool,
) -> bool {
    named && !has_prior_installation && !pin_installed && differs
}

/// Whether a staged pin moves with the publication (Lean
/// `PackPinMigration.publish`).
pub fn publish_pin(staged: bool, before_matches: bool, acp_permits: bool) -> bool {
    staged && before_matches && acp_permits
}

/// What a publication does with one pin (Lean `PackPinMigration.PinOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinOutcome {
    Untouched,
    Moved,
    Abort,
    Conflict,
}

/// The handoff of one pin (Lean `PackPinMigration.pinHandoff`).
pub fn pin_handoff(
    staged: bool,
    pinned: bool,
    before_matches: bool,
    acp_permits: bool,
) -> PinOutcome {
    if staged {
        if publish_pin(staged, before_matches, acp_permits) {
            PinOutcome::Moved
        } else {
            PinOutcome::Abort
        }
    } else if pinned {
        PinOutcome::Conflict
    } else {
        PinOutcome::Untouched
    }
}

/// What the publishing transaction observed of one pin (Lean
/// `PackPinMigration.PinObservation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct PinObservation {
    pub named: bool,
    pub replacing: bool,
    pub pin: Pin,
    pub before_matches: bool,
    pub acp_permits: bool,
}

impl PinObservation {
    pub fn staged(&self) -> bool {
        move_pin(self.named, self.replacing, self.pin)
    }

    pub fn outcome(&self) -> PinOutcome {
        pin_handoff(
            self.staged(),
            self.pin != Pin::Unpinned,
            self.before_matches,
            self.acp_permits,
        )
    }
}

/// What one plugin publication does (Lean `PackPinMigration.Publication`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Publication {
    Refused,
    Conflicted,
    Aborted,
    Published,
}

/// The one publishing transaction of a plugin install: the artifact and every
/// staged pin, or nothing (Lean `PackPinMigration.publication`).
pub fn publication(admitted: bool, pins: &[PinObservation]) -> Publication {
    let outcomes: Vec<PinOutcome> = pins.iter().map(PinObservation::outcome).collect();
    if !admitted {
        Publication::Refused
    } else if outcomes.contains(&PinOutcome::Conflict) {
        Publication::Conflicted
    } else if outcomes.contains(&PinOutcome::Abort) {
        Publication::Aborted
    } else {
        Publication::Published
    }
}

/// Which Tools documents an install moves the replaced pins of.
#[derive(Debug, Clone, Copy)]
pub enum PinsToMove<'a> {
    /// Exactly these Tools documents, each of which must pin a replaced
    /// digest.
    Named(&'a [String]),
    /// Every Tools document that pins a digest the install replaces.
    EveryPrevious,
}

impl PinPlan {
    /// The Tools documents whose pins the publication moves.
    pub fn moving(&self) -> Vec<String> {
        self.edits
            .iter()
            .map(|edit| edit.after.tools_id.clone())
            .collect()
    }

    /// The pins the plan found and what the publication would do with each.
    pub fn found(&self) -> &[FoundPin] {
        &self.found
    }

    /// What the publication decides if nothing changes before it runs.
    pub fn publication(&self) -> Publication {
        let pins: Vec<PinObservation> = self.found.iter().map(|pin| pin.observation).collect();
        publication(true, &pins)
    }

    /// What binds a preview to this plan: the plugins it publishes, the
    /// installation it replaces, every Tools before value it writes and every
    /// pin it found.
    pub fn digest(&self) -> String {
        let bound = serde_json::json!({
            "coordinate": self.coordinate,
            "next": self.next,
            "installation": self.installation,
            "edits": self.edits,
            "found": self.found,
        });
        format!(
            "sha256:{}",
            crate::plugin::store::content_digest_hex(bound.to_string().as_bytes())
        )
    }

    fn replacements(&self) -> BTreeMap<String, String> {
        let (namespace, _) = crate::pack::registry::split_pack_coordinate(&self.coordinate);
        self.next
            .iter()
            .map(|plugin| {
                (
                    format!("{namespace}/{}", plugin.name),
                    plugin.digest.clone(),
                )
            })
            .collect()
    }
}

fn update_tools(
    tools: &mut Tools,
    namespace: &str,
    previous: &[InstalledPackPlugin],
    next: &[InstalledPackPlugin],
) -> Vec<(String, String)> {
    let references = tools
        .integrations
        .as_mut()
        .and_then(|integrations| integrations.plugins.as_mut());
    let mut moved = Vec::new();
    for reference in references.into_iter().flatten() {
        let Some((reference_namespace, plugin)) = reference.plugin.split_once('/') else {
            continue;
        };
        if reference_namespace != namespace {
            continue;
        }
        let old = previous.iter().find(|entry| entry.name == plugin);
        let new = next.iter().find(|entry| entry.name == plugin);
        let pin = match (reference.digest.as_deref(), old) {
            (None, _) => Pin::Unpinned,
            (Some(digest), Some(old)) if digest == old.digest => Pin::Previous,
            _ => Pin::Different,
        };
        if let Some(new) = new.filter(|new| move_pin(true, Some(*new) != old, pin)) {
            reference.digest = Some(new.digest.clone());
            moved.push((reference.plugin.clone(), new.digest.clone()));
        }
    }
    moved
}

fn pin_installed_in_home(home: &std::path::Path, plugin: &str, digest: &str) -> bool {
    let Some((namespace, name)) = plugin.split_once('/') else {
        return false;
    };
    crate::plugin::store::read_record(home, namespace, name)
        .is_ok_and(|record| record.digest == digest)
}

fn update_tools_dangling(
    tools: &mut Tools,
    namespace: &str,
    home: &std::path::Path,
    named: bool,
    has_prior_installation: bool,
    next: &[InstalledPackPlugin],
) -> Vec<(String, String)> {
    let references = tools
        .integrations
        .as_mut()
        .and_then(|integrations| integrations.plugins.as_mut());
    let mut moved = Vec::new();
    for reference in references.into_iter().flatten() {
        let Some((reference_namespace, plugin)) = reference.plugin.split_once('/') else {
            continue;
        };
        if reference_namespace != namespace {
            continue;
        }
        let Some(current_digest) = reference.digest.as_deref() else {
            continue;
        };
        let Some(new) = next.iter().find(|entry| entry.name == plugin) else {
            continue;
        };
        let pin_installed = pin_installed_in_home(home, &reference.plugin, current_digest);
        let differs = current_digest != new.digest;
        if move_dangling_pin(named, has_prior_installation, pin_installed, differs) {
            reference.digest = Some(new.digest.clone());
            moved.push((reference.plugin.clone(), new.digest.clone()));
        }
    }
    moved
}

/// Every selection pinned to a digest other than the one `replacements`
/// publishes, once per Tools document and plugin.
async fn conflicts_in(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    replacements: &BTreeMap<String, String>,
) -> Result<Vec<super::PluginPinConflict>, PinMigrationError> {
    let mut seen = std::collections::BTreeSet::new();
    Ok(super::plugin_pin_conflicts(txn, owner, replacements)
        .await?
        .into_iter()
        .filter(|conflict| seen.insert((conflict.tools.clone(), conflict.plugin.clone())))
        .collect())
}

/// The pin moves an install of `root` publishes for the Tools documents
/// `named_tools` names; naming none prepares nothing.
pub(super) async fn prepare(
    access: &ConfigAccess,
    owner: &str,
    root: &PackIdentity,
    named_tools: &[String],
) -> Result<Option<PinPlan>, PinMigrationError> {
    prepare_for_home(access, owner, root, None, named_tools).await
}

/// [`prepare`] with optional local `plugin_home`: when `root` has no previous
/// installation record yet (e.g. an imported config), pins on `named_tools`
/// whose digests are not installed in `plugin_home` are migrated atomically
/// inside the install transaction.
pub(super) async fn prepare_for_home(
    access: &ConfigAccess,
    owner: &str,
    root: &PackIdentity,
    plugin_home: Option<&std::path::Path>,
    named_tools: &[String],
) -> Result<Option<PinPlan>, PinMigrationError> {
    if named_tools.is_empty() {
        return Ok(None);
    }
    plan_pins_for_home(
        access,
        owner,
        &root.coordinate,
        &root.plugins,
        plugin_home,
        PinsToMove::Named(named_tools),
    )
    .await
    .map(Some)
}

/// [`prepare_for_home`] for the plugins `archive` publishes.
pub async fn prepare_archive_for_home(
    access: &ConfigAccess,
    owner: &str,
    archive: &crate::pack::archive::PackArchive,
    plugin_home: Option<&std::path::Path>,
    named_tools: &[String],
) -> Result<Option<PinPlan>, PinMigrationError> {
    if named_tools.is_empty() {
        return Ok(None);
    }
    let manifest = archive.manifest();
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let next = archive_installed_plugins(archive)?;
    plan_pins_for_home(
        access,
        owner,
        &coordinate,
        &next,
        plugin_home,
        PinsToMove::Named(named_tools),
    )
    .await
    .map(Some)
}

fn archive_installed_plugins(
    archive: &crate::pack::archive::PackArchive,
) -> Result<Vec<InstalledPackPlugin>, PinMigrationError> {
    Ok(crate::pack::plugin_lifecycle::published_digests(archive)?
        .into_iter()
        .filter_map(|(plugin, digest)| {
            plugin.split_once('/').map(|(_, name)| InstalledPackPlugin {
                name: name.to_owned(),
                digest,
            })
        })
        .collect())
}

/// Tools document IDs on `owner` that pin a plugin `archive` publishes to a
/// digest not installed in `home`, excluding Tools documents `archive` itself
/// authors.
pub async fn dangling_pin_tools(
    access: &ConfigAccess,
    owner: &str,
    home: &std::path::Path,
    archive: &crate::pack::archive::PackArchive,
) -> Result<Vec<String>, PinMigrationError> {
    let replacements: BTreeMap<String, String> =
        crate::pack::plugin_lifecycle::published_digests(archive)?
            .into_iter()
            .collect();
    if replacements.is_empty() {
        return Ok(Vec::new());
    }
    let authored_tools: std::collections::BTreeSet<String> = archive
        .manifest()
        .config
        .as_deref()
        .and_then(|path| archive.asset(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|value| value.get("tools").and_then(Value::as_array).cloned())
        .into_iter()
        .flatten()
        .filter_map(|row| {
            row.get("tools_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    access
        .transact_readonly("pack.pin_migration.dangling", |txn| {
            let replacements = &replacements;
            let authored_tools = &authored_tools;
            Box::pin(async move {
                let conflicts = conflicts_in(txn, owner, replacements).await?;
                Ok::<_, PinMigrationError>(
                    conflicts
                        .into_iter()
                        .filter(|conflict| {
                            !authored_tools.contains(&conflict.tools)
                                && !pin_installed_in_home(home, &conflict.plugin, &conflict.pin)
                        })
                        .map(|conflict| conflict.tools)
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                )
            })
        })
        .await
}

/// [`plan_pins`] for the plugins `archive` publishes, by the digests the
/// plugin store records them under.
pub async fn plan_archive_pins(
    access: &ConfigAccess,
    owner: &str,
    archive: &crate::pack::archive::PackArchive,
    moving: PinsToMove<'_>,
) -> Result<PinPlan, PinMigrationError> {
    plan_archive_pins_for_home(access, owner, archive, None, moving).await
}

/// [`plan_archive_pins`] with an optional local `plugin_home` so first-install
/// dangling pins (Lean `PackPinMigration.stageDangling`) are classified through
/// the same owner that `prepare_archive_for_home` executes.
pub async fn plan_archive_pins_for_home(
    access: &ConfigAccess,
    owner: &str,
    archive: &crate::pack::archive::PackArchive,
    plugin_home: Option<&std::path::Path>,
    moving: PinsToMove<'_>,
) -> Result<PinPlan, PinMigrationError> {
    let manifest = archive.manifest();
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let next = archive_installed_plugins(archive)?;
    plan_pins_for_home(access, owner, &coordinate, &next, plugin_home, moving).await
}

/// Reads, in one transaction, the installation `next` replaces, every pin
/// that names a digest it replaces, and the Tools documents whose pins it
/// moves.
pub async fn plan_pins(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    next: &[InstalledPackPlugin],
    moving: PinsToMove<'_>,
) -> Result<PinPlan, PinMigrationError> {
    plan_pins_for_home(access, owner, coordinate, next, None, moving).await
}

async fn plan_pins_for_home(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    next: &[InstalledPackPlugin],
    plugin_home: Option<&std::path::Path>,
    moving: PinsToMove<'_>,
) -> Result<PinPlan, PinMigrationError> {
    let named = match moving {
        PinsToMove::Named(names) => {
            let mut names = names.to_vec();
            names.sort();
            if let Some(duplicate) = names.windows(2).find(|pair| pair[0] == pair[1]) {
                return Err(PinMigrationError::Duplicate(duplicate[0].clone()));
            }
            Some(names)
        }
        PinsToMove::EveryPrevious => None,
    };
    access
        .transact_readonly("pack.pin_migration.prepare", |txn| {
            let named = &named;
            Box::pin(async move {
                let installation =
                    PreviousInstallation::read_optional(txn, owner, coordinate).await?;
                let mut plan = PinPlan {
                    coordinate: coordinate.to_owned(),
                    next: next.to_vec(),
                    installation,
                    edits: Vec::new(),
                    found: Vec::new(),
                };
                let conflicts = conflicts_in(txn, owner, &plan.replacements()).await?;
                let replaced = plan.installation.clone();
                let previous = |plugin: &str| {
                    replaced
                        .as_ref()
                        .and_then(|installation| installation.digest_of(plugin))
                        .map(str::to_owned)
                };
                let names: Vec<String> = match named {
                    Some(names) => names.clone(),
                    None => conflicts
                        .iter()
                        .filter(|conflict| match (&replaced, plugin_home) {
                            (Some(_), _) => {
                                previous(&conflict.plugin).as_deref() == Some(conflict.pin.as_str())
                            }
                            (None, Some(home)) => move_dangling_pin(
                                true,
                                false,
                                pin_installed_in_home(home, &conflict.plugin, &conflict.pin),
                                conflict.pin != conflict.replacement,
                            ),
                            (None, None) => false,
                        })
                        .map(|conflict| conflict.tools.clone())
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                };
                for conflict in &conflicts {
                    let before = previous(&conflict.plugin);
                    let dangling = replaced.is_none()
                        && plugin_home.is_some_and(|home| {
                            move_dangling_pin(
                                true,
                                false,
                                pin_installed_in_home(home, &conflict.plugin, &conflict.pin),
                                conflict.pin != conflict.replacement,
                            )
                        });
                    plan.found.push(FoundPin {
                        tools: conflict.tools.clone(),
                        plugin: conflict.plugin.clone(),
                        pin: conflict.pin.clone(),
                        observation: PinObservation {
                            named: names.contains(&conflict.tools),
                            replacing: dangling
                                || before
                                    .as_deref()
                                    .is_some_and(|before| before != conflict.replacement),
                            pin: if dangling || before.as_deref() == Some(conflict.pin.as_str()) {
                                Pin::Previous
                            } else {
                                Pin::Different
                            },
                            before_matches: true,
                            acp_permits: true,
                        },
                    });
                }
                if names.is_empty() {
                    return Ok(plan);
                }
                let (namespace, _) = crate::pack::registry::split_pack_coordinate(coordinate);
                for id in &names {
                    let (doc_id, before) =
                        read_desired_state_record_in_txn(txn, Collection::Tools, owner, id)
                            .await?
                            .ok_or_else(|| PinMigrationError::ToolsMissing(id.clone()))?;
                    let mut after: Tools = gents_documents::decode_desired_state_document(&before)
                        .map_err(|source| PinMigrationError::Decode {
                            id: id.clone(),
                            source,
                        })?;
                    let expected_pins = match (&replaced, plugin_home) {
                        (Some(installation), _) => {
                            update_tools(&mut after, namespace, &installation.plugins, next)
                        }
                        (None, Some(home)) => {
                            update_tools_dangling(&mut after, namespace, home, true, false, next)
                        }
                        (None, None) => return Err(PinMigrationError::PreviousInstallationMissing),
                    };
                    if expected_pins.is_empty() {
                        return Err(PinMigrationError::MatchingPinMissing(id.clone()));
                    }
                    plan.edits.push(PinEdit {
                        doc_id,
                        before,
                        after,
                        expected_pins,
                    });
                }
                Ok::<_, PinMigrationError>(plan)
            })
        })
        .await
}

pub(super) async fn transact_publication<'a, T, E, F>(
    access: &'a ConfigAccess,
    operation: &'static str,
    migration: Option<&PinPlan>,
    callback: F,
) -> Result<T, TransactionFinalityError<E>>
where
    T: Send + 'a,
    E: TransactionFailure + From<ConfigClientError> + Send + 'a,
    F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
{
    if migration.is_some() {
        access
            .transact_signed_conflict_rebuild_with_finality(operation, callback)
            .await
    } else {
        access
            .transact_write_with_finality(operation, callback)
            .await
    }
}

/// Observes, in the publishing transaction, every pin the plan staged and
/// every pin that names a digest `published` replaces, decides the
/// publication by Lean `PackPinMigration.publication`, and writes the staged
/// moves only when it publishes.
pub(super) async fn apply(
    plan: Option<&PinPlan>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    published: Option<&PackIdentity>,
    policy: &dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<(), PinMigrationError> {
    let Some(plan) = plan else {
        return Ok(());
    };
    let sorted = |plugins: &[InstalledPackPlugin]| {
        let mut plugins = plugins.to_vec();
        plugins.sort_by(|left, right| left.name.cmp(&right.name));
        plugins
    };
    let unchanged = published.is_some_and(|published| {
        published.coordinate == plan.coordinate && sorted(&published.plugins) == sorted(&plan.next)
    }) && PreviousInstallation::read_optional(txn, owner, &plan.coordinate).await?
        == plan.installation;
    let mut observations = Vec::new();
    let mut staged = std::collections::BTreeSet::new();
    let mut edit_matches = BTreeMap::new();
    let mut changed = (!unchanged).then_some(PinMigrationError::InstallationChanged);
    for edit in &plan.edits {
        let tools = &edit.after.tools_id;
        let before_matches =
            unchanged && edit.current(txn, owner).await?.as_ref() == Some(&edit.before);
        if !before_matches && changed.is_none() {
            changed = Some(PinMigrationError::ToolsChanged(tools.clone()));
        }
        edit_matches.insert(tools.clone(), before_matches);
        for (plugin, _) in &edit.expected_pins {
            staged.insert((tools.clone(), plugin.clone()));
            observations.push(PinObservation {
                named: true,
                replacing: true,
                pin: Pin::Previous,
                before_matches,
                acp_permits: true,
            });
        }
    }
    let mut surviving = None;
    for conflict in conflicts_in(txn, owner, &plan.replacements()).await? {
        if staged.contains(&(conflict.tools.clone(), conflict.plugin.clone())) {
            continue;
        }
        let previous = plan
            .installation
            .as_ref()
            .and_then(|installation| installation.digest_of(&conflict.plugin));
        let observation = PinObservation {
            named: edit_matches.contains_key(&conflict.tools),
            replacing: previous.is_some_and(|previous| previous != conflict.replacement),
            pin: if previous == Some(conflict.pin.as_str()) {
                Pin::Previous
            } else {
                Pin::Different
            },
            before_matches: edit_matches.get(&conflict.tools).copied().unwrap_or(true),
            acp_permits: true,
        };
        if observation.outcome() == PinOutcome::Conflict && surviving.is_none() {
            surviving = Some(PinMigrationError::PinSurvives {
                tools: conflict.tools,
                plugin: conflict.plugin,
                pin: conflict.pin,
            });
        }
        observations.push(observation);
    }
    match publication(true, &observations) {
        Publication::Published => {}
        Publication::Conflicted => {
            return Err(surviving.unwrap_or(PinMigrationError::InstallationChanged))
        }
        Publication::Aborted | Publication::Refused => {
            return Err(changed.unwrap_or(PinMigrationError::InstallationChanged))
        }
    }
    for edit in &plan.edits {
        write_tools_document_for_tenant_in_txn(txn, &edit.after, edit.tenant_id(), policy)
            .await
            .map_err(|source| {
                if source.config_client_error().is_some_and(|error| {
                    error.is_permission_denied() || error.is_missing_or_denied_write()
                }) {
                    PinMigrationError::WriteRefused {
                        tools: edit.after.tools_id.clone(),
                        source,
                    }
                } else {
                    PinMigrationError::Write(source)
                }
            })?;
    }
    Ok(())
}

pub(super) async fn verify(
    migration: Option<&PinPlan>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
) -> Result<(), PinMigrationError> {
    let Some(migration) = migration else {
        return Ok(());
    };
    if PreviousInstallation::read_optional(txn, owner, &migration.coordinate).await?
        != migration.installation
    {
        return Err(PinMigrationError::InstallationChanged);
    }
    for edit in &migration.edits {
        if edit.current(txn, owner).await?.as_ref() != Some(&edit.before) {
            return Err(PinMigrationError::ToolsChanged(edit.after.tools_id.clone()));
        }
    }
    Ok(())
}

pub(super) async fn publish(
    migration: Option<&PinPlan>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    policy: &dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<(), PinMigrationError> {
    let Some(migration) = migration else {
        return Ok(());
    };
    for edit in &migration.edits {
        let current = edit
            .current(txn, owner)
            .await?
            .ok_or_else(|| PinMigrationError::ToolsChanged(edit.after.tools_id.clone()))?;
        if current == edit.before {
            write_tools_document_for_tenant_in_txn(txn, &edit.after, edit.tenant_id(), policy)
                .await?;
        } else if !edit.contains_expected_pins(current)? {
            return Err(PinMigrationError::ReviewedPinsConflict(
                edit.after.tools_id.clone(),
            ));
        }
    }
    Ok(())
}

impl PinEdit {
    fn tenant_id(&self) -> Option<&str> {
        self.before
            .get("tenant_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
    }

    async fn current(
        &self,
        txn: &ConfigApplyTxn<'_>,
        owner: &str,
    ) -> Result<Option<Value>, PinMigrationError> {
        Ok(read_desired_state_record_scoped_in_txn(
            txn,
            Collection::Tools,
            owner,
            self.tenant_id()
                .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID),
            &self.after.tools_id,
        )
        .await?
        .filter(|(doc_id, _)| doc_id == &self.doc_id)
        .map(|(_, value)| value))
    }

    fn contains_expected_pins(&self, current: Value) -> Result<bool, PinMigrationError> {
        let tools: Tools =
            gents_documents::decode_desired_state_document(&current).map_err(|source| {
                PinMigrationError::Decode {
                    id: self.after.tools_id.clone(),
                    source,
                }
            })?;
        let references = tools
            .integrations
            .and_then(|integrations| integrations.plugins)
            .unwrap_or_default();
        Ok(self.expected_pins.iter().all(|(plugin, digest)| {
            references.iter().any(|reference| {
                &reference.plugin == plugin && reference.digest.as_ref() == Some(digest)
            })
        }))
    }
}

#[cfg(test)]
mod tests;
