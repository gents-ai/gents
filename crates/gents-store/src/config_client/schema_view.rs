//! Which views the node may hold (Lean `SchemaView`).

#[cfg(feature = "embedded-node")]
mod gate;
mod reach;

use rapidhash::RapidHashMap;
use schema::CollectionVersion;
use serde::{Deserialize, Serialize};
#[cfg(feature = "embedded-node")]
use serde_json::Value;

#[cfg(feature = "embedded-node")]
pub(super) use gate::SchemaChangeWindow;

#[cfg(feature = "embedded-node")]
use super::ConfigAccess;
use super::ConfigClientError;

/// Lean `SchemaView.Storage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewStorage {
    Virtual,
    Materialized,
    Downsample,
}

impl ViewStorage {
    fn of(target: &CollectionVersion) -> Self {
        if target.downsample_interval.is_some() {
            Self::Downsample
        } else if target.is_materialized {
            Self::Materialized
        } else {
            Self::Virtual
        }
    }

    /// Lean `SchemaView.Storage.copiesSource`.
    pub fn copies_source(self) -> bool {
        self != Self::Virtual
    }
}

/// Lean `SchemaView.Source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewSource {
    Application,
    Runtime,
    Unknown,
}

/// Lean `SchemaView.Refusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum SchemaViewRefusal {
    #[error("a view's own @policy is not enforced")]
    TargetPolicy,
    #[error("no active collection has that name")]
    SourceUnknown,
    #[error("it is a Gents-managed collection")]
    RuntimeSource,
    #[error("it has a @policy and the view would serve a stored copy of it")]
    ProtectedSource,
}

/// Lean `SchemaView.Reached`: one collection a view's source query reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachedCollection {
    pub name: String,
    pub source: ViewSource,
    pub has_policy: bool,
    pub behind_copy: bool,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("view {view} is refused over {collection}: {refusal}")]
pub struct SchemaViewRefused {
    pub view: String,
    pub storage: ViewStorage,
    pub collection: String,
    /// Whether `collection` is read through an existing view that holds a
    /// copy of it.
    pub behind_copy: bool,
    pub refusal: SchemaViewRefusal,
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaViewError {
    #[error(transparent)]
    Refused(#[from] SchemaViewRefused),
    #[error("view source query is invalid")]
    Query(#[source] Box<query::QueryError>),
    #[error("view SDL is invalid")]
    Sdl(#[source] Box<query::QueryError>),
    #[error("a view selects one source collection, and this query selects {0}")]
    SourceCount(usize),
    #[error("view SDL declares no collection")]
    NoTarget,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[cfg(feature = "embedded-node")]
    #[error(fmt = gents_protocol::error_chain::held)]
    Permission(#[source] Box<super::schema_gate::SchemaChangeError>),
    #[error("{0}")]
    ConfigClient(#[from] ConfigClientError),
}

/// Lean `SchemaView.sourceRefusal`.
pub fn view_source_refusal(
    storage: ViewStorage,
    target_has_policy: bool,
    source: ViewSource,
    source_has_policy: bool,
    behind_copy: bool,
) -> Option<SchemaViewRefusal> {
    let copies_source = storage.copies_source() || behind_copy;
    if target_has_policy {
        return Some(SchemaViewRefusal::TargetPolicy);
    }
    match source {
        ViewSource::Unknown => Some(SchemaViewRefusal::SourceUnknown),
        ViewSource::Runtime => Some(SchemaViewRefusal::RuntimeSource),
        ViewSource::Application if copies_source && source_has_policy => {
            Some(SchemaViewRefusal::ProtectedSource)
        }
        ViewSource::Application => None,
    }
}

/// Lean `SchemaView.refusal`: `reach` is the source query's root, then every
/// other collection it reads.
pub fn view_refusal(
    storage: ViewStorage,
    target_has_policy: bool,
    reach: &[ReachedCollection],
) -> Option<(&ReachedCollection, SchemaViewRefusal)> {
    reach.iter().find_map(|reached| {
        view_source_refusal(
            storage,
            target_has_policy,
            reached.source,
            reached.has_policy,
            reached.behind_copy,
        )
        .map(|refusal| (reached, refusal))
    })
}

/// Lean `SchemaView.changeRefusal`.
pub fn view_change_refusal(
    established: bool,
    before: Option<SchemaViewRefusal>,
    after: Option<SchemaViewRefusal>,
) -> Option<SchemaViewRefusal> {
    if established || before.is_none() {
        after
    } else {
        None
    }
}

fn refused_view(
    view: &CollectionVersion,
    storage: ViewStorage,
    target_has_policy: bool,
    reach: &[ReachedCollection],
) -> Option<SchemaViewRefused> {
    view_refusal(storage, target_has_policy, reach).map(|(reached, refusal)| SchemaViewRefused {
        view: view.name.clone(),
        storage,
        collection: reached.name.clone(),
        behind_copy: reached.behind_copy,
        refusal,
    })
}

/// Lean `SchemaView.refusal` of a view `live` holds, over `live`.
fn held_view_refusal(
    view: &CollectionVersion,
    live: &[CollectionVersion],
) -> Option<SchemaViewRefused> {
    let source = reach::stored_source(view)?;
    refused_view(
        view,
        ViewStorage::of(view),
        reach::has_policy(view),
        &reach::reach(&source.query, live),
    )
}

/// Lean `SchemaView.changeRefusal` for each active view among `after`, the
/// definitions a schema change leaves of `before`.
fn schema_change_refusal(
    before: &[CollectionVersion],
    after: &[CollectionVersion],
) -> Option<SchemaViewRefused> {
    after
        .iter()
        .filter(|view| view.is_active && reach::stored_source(view).is_some())
        .find_map(|view| {
            let established = !before.iter().any(|held| held.is_active && held == view);
            let held_before = if established {
                None
            } else {
                held_view_refusal(view, before)
            };
            let held_after = held_view_refusal(view, after)?;
            view_change_refusal(
                established,
                held_before.map(|refused| refused.refusal),
                Some(held_after.refusal),
            )
            .map(|_| held_after)
        })
}

/// A schema change whose resulting views are decided before it is published.
#[cfg(feature = "embedded-node")]
pub(super) enum SchemaChange {
    Patch(Value),
    Activate(String),
}

#[cfg(feature = "embedded-node")]
fn decoded(versions: Vec<Value>) -> Result<Vec<CollectionVersion>, serde_json::Error> {
    versions.into_iter().map(serde_json::from_value).collect()
}

/// Refuses a view over `live` that this node must not hold (Lean
/// `SchemaView.refusal`).
#[cfg(feature = "embedded-node")]
pub(super) fn check_view_over(
    live: &[CollectionVersion],
    query: &str,
    sdl: &str,
) -> Result<(), SchemaViewError> {
    let wrapped = format!("query {{ {} }}", query.trim());
    let selects =
        query::parse_query(&wrapped).map_err(|error| SchemaViewError::Query(Box::new(error)))?;
    let [select] = selects.as_slice() else {
        return Err(SchemaViewError::SourceCount(selects.len()));
    };
    let mut known = RapidHashMap::default();
    for active in [false, true] {
        known.extend(
            live.iter()
                .filter(|held| held.is_active == active)
                .map(|held| (held.name.clone(), held.collection_id.clone())),
        );
    }
    let targets = query::parse_sdl_with_known_collections(sdl, known)
        .map_err(|error| SchemaViewError::Sdl(Box::new(error)))?;
    if targets.is_empty() {
        return Err(SchemaViewError::NoTarget);
    }
    let reach = reach::reach(&query::select_to_go_json(select), live);
    match targets.iter().find_map(|target| {
        refused_view(
            target,
            ViewStorage::of(target),
            target.policy.is_some(),
            &reach,
        )
    }) {
        Some(refused) => Err(refused.into()),
        None => Ok(()),
    }
}

/// Refuses a schema change leaving `after` from `before` when it introduces or
/// widens an unpermitted view (Lean `SchemaView.changeRefusal`).
#[cfg(feature = "embedded-node")]
pub(super) fn check_change_over(
    before: &[CollectionVersion],
    after: &[CollectionVersion],
) -> Result<(), SchemaViewError> {
    match schema_change_refusal(before, after) {
        Some(refused) => Err(refused.into()),
        None => Ok(()),
    }
}

#[cfg(feature = "embedded-node")]
impl ConfigAccess {
    /// Refuses a view this node must not hold (Lean `SchemaView.refusal`),
    /// before DefraDB is asked to create it.
    ///
    /// External premise (pinned DefraDB `add_view`, `build_view_cache`,
    /// `bootstrap_downsamples_as`, `plan_with_index_info`): `add_view` parses
    /// the target SDL beside the collections the node holds and builds a
    /// materialized view's cache and a downsample's windows before it
    /// returns, reading the source with no identity and no document access
    /// control; a read of a materialized view returns the cache without
    /// consulting a policy; a virtual view plans its source query under the
    /// reader, which keeps each source collection's policy; and a `@policy`
    /// on a view's target, a downsample's included, keeps no reader from its
    /// rows. The stored source query is
    /// `select_to_go_json` of the one selection the query text parses to.
    pub async fn check_schema_view(&self, query: &str, sdl: &str) -> Result<(), SchemaViewError> {
        let live = decoded(self.collection_versions().await?)?;
        check_view_over(&live, query, sdl)
    }

    /// Refuses a collection patch that would leave a view this node must not
    /// hold (Lean `SchemaView.changeRefusal`), before it is published.
    pub async fn check_schema_patch(&self, patch: &Value) -> Result<(), SchemaViewError> {
        self.check_schema_change(SchemaChange::Patch(patch.clone()))
            .await
    }

    /// Refuses the activation of a collection version that would leave a view
    /// this node must not hold (Lean `SchemaView.changeRefusal`).
    pub async fn check_schema_activation(&self, version_id: &str) -> Result<(), SchemaViewError> {
        self.check_schema_change(SchemaChange::Activate(version_id.to_owned()))
            .await
    }

    async fn check_schema_change(&self, change: SchemaChange) -> Result<(), SchemaViewError> {
        let before = decoded(self.collection_versions().await?)?;
        let after = decoded(self.collection_versions_after(change).await?)?;
        check_change_over(&before, &after)
    }
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests;
