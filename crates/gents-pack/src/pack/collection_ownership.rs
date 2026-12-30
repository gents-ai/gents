use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use gents_documents::ConfigReferences;
use gents_store::config_client::{
    collection_schema_contract_digest, ConfigAccess, SchemaInstallError,
};
use serde::{Deserialize, Serialize};

use super::archive::PackArchive;

mod schema_phase;
pub use schema_phase::{
    apply_pack_schemas_if_present, apply_schema_inputs, discover_schema_inputs, PackSchemaPhase,
    RegisteredPolicy, SchemaApplyFileResult, SchemaApplyPatchResult, SchemaInput,
};

/// Lean `Pack.CollectionOwnership.LiveState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveCollectionState {
    Missing,
    MatchingOwned,
    MatchingExternal,
    Incompatible,
}

/// Lean `Pack.CollectionOwnership.InstallOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionInstallOutcome {
    Publish,
    ShareOwned,
    ShareExternal,
    RefuseRuntime,
    RefuseIncompatible,
}

/// Lean `Pack.CollectionOwnership.admitCollection`.
pub fn admit_collection(is_runtime: bool, live: LiveCollectionState) -> CollectionInstallOutcome {
    if is_runtime {
        return CollectionInstallOutcome::RefuseRuntime;
    }
    match live {
        LiveCollectionState::Missing => CollectionInstallOutcome::Publish,
        LiveCollectionState::MatchingOwned => CollectionInstallOutcome::ShareOwned,
        LiveCollectionState::MatchingExternal => CollectionInstallOutcome::ShareExternal,
        LiveCollectionState::Incompatible => CollectionInstallOutcome::RefuseIncompatible,
    }
}

/// Lean `Pack.CollectionOwnership.RemovalOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionRemovalOutcome {
    SkipRuntime,
    SkipAbsent,
    PreserveByDefault,
    KeepPreExisting,
    KeepCoOwned,
    KeepInUse,
    EligibleForCleanup,
}

/// Lean `Pack.CollectionOwnership.removalDecision`.
pub fn removal_decision(
    with_collections: bool,
    is_runtime: bool,
    exists_on_node: bool,
    pack_owned: bool,
    other_pack_users: bool,
    other_node_users: bool,
) -> CollectionRemovalOutcome {
    if is_runtime {
        CollectionRemovalOutcome::SkipRuntime
    } else if !exists_on_node {
        CollectionRemovalOutcome::SkipAbsent
    } else if !with_collections {
        CollectionRemovalOutcome::PreserveByDefault
    } else if !pack_owned {
        CollectionRemovalOutcome::KeepPreExisting
    } else if other_pack_users {
        CollectionRemovalOutcome::KeepCoOwned
    } else if other_node_users {
        CollectionRemovalOutcome::KeepInUse
    } else {
        CollectionRemovalOutcome::EligibleForCleanup
    }
}

/// One collection declared by an installed pack, recorded on `PackInstallation.collections`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordedCollection {
    pub name: String,
    pub schema_digest: String,
    pub pack_owned: bool,
    #[serde(default)]
    pub introduced_by_pack: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackDeclaredCollectionStatus {
    pub name: String,
    pub published_by_this_pack: bool,
    pub already_live_before_install: bool,
    pub published_by_other_pack_in_same_graph: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CollectionOwnershipError {
    #[error(
        "pack {pack} declares built-in runtime collection {collection:?}; built-in collections are owned by Gents and cannot be declared or patched by packs. Nothing was published"
    )]
    RuntimeCollision { pack: String, collection: String },
    #[error(
        "pack {pack} declares collection {collection:?} with a schema incompatible with {existing_owner}: {detail}. Nothing was published"
    )]
    SchemaConflict {
        pack: String,
        collection: String,
        existing_owner: String,
        detail: String,
    },
}

/// One pack's schema SDL, patch, and document policy inputs to pre-publish validation.
#[derive(Debug, Clone)]
pub struct PackSchemaInput {
    pub coordinate: String,
    pub sdl_files: Vec<(String, String)>,
    pub patch_files: Vec<(String, String)>,
    pub policy_files: Vec<(String, String)>,
}

impl PackSchemaInput {
    pub fn from_archive(archive: &PackArchive) -> Result<Self> {
        let manifest = archive.manifest();
        let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
        let mut patch_files = Vec::new();
        for path in manifest
            .metadata
            .assets
            .iter()
            .map(String::as_str)
            .filter(|path| {
                path.starts_with("schemas/")
                    && (path.ends_with(".patch.json") || path.ends_with(".json-patch"))
            })
            .collect::<BTreeSet<_>>()
        {
            let raw = std::str::from_utf8(archive.asset(path)?)
                .with_context(|| format!("pack schema patch {path:?} is not UTF-8"))?;
            patch_files.push((path.to_owned(), raw.to_owned()));
        }
        let mut sdl_files = Vec::new();
        for path in super::installation::sdl_paths(manifest) {
            let sdl = std::str::from_utf8(archive.asset(path)?)
                .with_context(|| format!("pack schema {path:?} is not UTF-8"))?;
            sdl_files.push((path.to_owned(), sdl.to_owned()));
        }
        let mut policy_files = Vec::new();
        for path in super::installation::policy_paths(manifest) {
            let raw = std::str::from_utf8(archive.asset(path)?)
                .with_context(|| format!("pack policy {path:?} is not UTF-8"))?;
            policy_files.push((path.to_owned(), raw.to_owned()));
        }
        Ok(Self {
            coordinate,
            sdl_files,
            patch_files,
            policy_files,
        })
    }
}

/// One SDL file scheduled for publication after whole-graph validation succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSchemaPublication {
    pub coordinate: String,
    pub path: String,
    pub sdl: String,
    pub artifact_digest: String,
    pub collections: Vec<String>,
    pub has_patches: bool,
}

/// One schema file in a pack graph (whether newly published or already live).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSchemaFile {
    pub coordinate: String,
    pub path: String,
    pub sdl: String,
    pub collections: Vec<String>,
    pub has_patches: bool,
}

/// One additive patch file scheduled for application after SDL publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSchemaPatch {
    pub coordinate: String,
    pub path: String,
    pub raw: String,
}

/// Result of pre-publish validation across an entire pack install graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackGraphSchemaPlan {
    pub policies: Vec<super::collection_policy::PlannedPolicyRegistration>,
    pub publications: Vec<PlannedSchemaPublication>,
    pub schema_files: Vec<PlannedSchemaFile>,
    pub patches: Vec<PlannedSchemaPatch>,
    pub pack_collections: BTreeMap<String, Vec<RecordedCollection>>,
    pub declared_collections: BTreeMap<String, Vec<PackDeclaredCollectionStatus>>,
    pub created_collections: Vec<String>,
    pub shared_collections: Vec<String>,
}

impl PackGraphSchemaPlan {
    pub fn owned_collections_for(&self, coordinate: &str) -> Vec<String> {
        self.pack_collections
            .get(coordinate)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| entry.pack_owned)
                    .map(|entry| entry.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Newly published collections held until the document install transaction finishes.
#[derive(Debug, Clone, Default)]
pub struct AppliedPackGraphSchemas {
    pub published_collections: Vec<String>,
    pub plan: PackGraphSchemaPlan,
    pub phase: Option<PackSchemaPhase>,
    pub owner: Option<String>,
}

impl AppliedPackGraphSchemas {
    /// Rolls back only collections newly published by this install after a
    /// confirmed document-transaction rejection. Pre-existing, shared, and
    /// concurrently adopted collections are never touched.
    pub async fn rollback(&self, access: &ConfigAccess) -> Result<()> {
        if self.published_collections.is_empty() {
            return Ok(());
        }
        let adopted: BTreeSet<String> = match self.owner.as_deref() {
            Some(owner) => list_pack_collection_records(access, owner)
                .await?
                .into_values()
                .flatten()
                .map(|entry| entry.name)
                .collect(),
            None => BTreeSet::new(),
        };
        let safe_to_remove: Vec<String> = self
            .published_collections
            .iter()
            .filter(|name| !adopted.contains(name.as_str()))
            .cloned()
            .collect();
        rollback_published_collections(access, &safe_to_remove).await
    }
}

pub async fn rollback_published_collections(
    access: &ConfigAccess,
    published: &[String],
) -> Result<()> {
    if published.is_empty() {
        return Ok(());
    }
    let to_remove: Vec<String> = published
        .iter()
        .filter(|name| !gents_store::schema::catalog::is_runtime_collection(name))
        .cloned()
        .collect();
    if to_remove.is_empty() {
        return Ok(());
    }
    access.remove_collections(&to_remove).await?;
    Ok(())
}

fn pack_collection_records_query(owner: &str) -> gents_protocol::document_query::Rendered {
    use gents_protocol::document_query::{
        fields::pack_installation as fields, Filter, Query, Selection,
    };
    Query::select(
        Selection::new()
            .field(fields::COORDINATE)
            .field(fields::COLLECTIONS)
            .field(fields::PLUGIN_STORE),
    )
    .filter(Filter::eq(fields::NODE_DID, owner))
    .render()
}

fn parse_pack_collection_records(
    response: &serde_json::Value,
) -> Result<BTreeMap<String, Vec<RecordedCollection>>> {
    let rows = response["data"][gents_protocol::schemas::PACK_INSTALLATION_NAME]
        .as_array()
        .context("reading pack installation collection records")?;
    let mut records = BTreeMap::new();
    for row in rows {
        if row["plugin_store"].as_bool() == Some(true) {
            continue;
        }
        let Some(coordinate) = row["coordinate"].as_str() else {
            continue;
        };
        let collections: Vec<RecordedCollection> = match row.get("collections") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(value) => serde_json::from_value(value.clone()).with_context(|| {
                format!("installation record {coordinate:?} has a malformed collections field")
            })?,
        };
        records.insert(coordinate.to_owned(), collections);
    }
    Ok(records)
}

/// Existing `PackInstallation` collection records on `owner`, keyed by pack coordinate.
pub async fn list_pack_collection_records(
    access: &ConfigAccess,
    owner: &str,
) -> Result<BTreeMap<String, Vec<RecordedCollection>>> {
    if access
        .collection_version(gents_protocol::schemas::PACK_INSTALLATION_NAME)
        .await?
        .is_none()
    {
        return Ok(BTreeMap::new());
    }
    let query = pack_collection_records_query(owner);
    let response = access.read(&query).await?;
    parse_pack_collection_records(&response)
}

pub async fn list_pack_collection_records_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
) -> Result<BTreeMap<String, Vec<RecordedCollection>>> {
    if txn
        .collection_version(gents_protocol::schemas::PACK_INSTALLATION_NAME)
        .await?
        .is_none()
    {
        return Ok(BTreeMap::new());
    }
    let query = pack_collection_records_query(owner);
    let response = txn
        .execute_with_variables(&query.document, &query.variables)
        .await?;
    parse_pack_collection_records(&response)
}

struct PlannedCollectionEntry {
    schema_digest: String,
    owner_pack: String,
    pack_owned: bool,
    already_live_before_install: bool,
}

/// Validates every schema file across `packs` (dependencies and root) against
/// built-in runtime collections, existing node collections, existing pack
/// ownership records, and earlier declarations in the same install graph before
/// publishing any schema.
pub async fn plan_pack_graph_schemas(
    access: &ConfigAccess,
    owner: &str,
    packs: &[PackSchemaInput],
) -> Result<PackGraphSchemaPlan> {
    let existing_records = list_pack_collection_records(access, owner).await?;
    let mut owners_by_collection: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut pack_owned_collections: BTreeSet<String> = BTreeSet::new();
    for (coordinate, entries) in &existing_records {
        for entry in entries {
            owners_by_collection
                .entry(entry.name.clone())
                .or_default()
                .push(coordinate.clone());
            if entry.pack_owned {
                pack_owned_collections.insert(entry.name.clone());
            }
        }
    }

    let mut planned: BTreeMap<String, PlannedCollectionEntry> = BTreeMap::new();
    let mut planned_policies: BTreeMap<
        String,
        super::collection_policy::PlannedPolicyRegistration,
    > = BTreeMap::new();
    let mut publications = Vec::new();
    let mut schema_files = Vec::new();
    let mut patches = Vec::new();
    let mut pack_collections: BTreeMap<String, Vec<RecordedCollection>> = BTreeMap::new();
    let mut declared_collections: BTreeMap<String, Vec<PackDeclaredCollectionStatus>> =
        BTreeMap::new();
    let mut created_collections = BTreeSet::new();
    let mut shared_collections = BTreeSet::new();

    for pack in packs {
        let has_patches = !pack.patch_files.is_empty();
        let declared_policies = super::collection_policy::DeclaredPackPolicies::parse_for_access(
            access,
            Some(owner),
            &pack.coordinate,
            &pack.policy_files,
        )
        .await?;
        let mut recorded_for_pack: BTreeMap<String, RecordedCollection> = BTreeMap::new();
        let mut declared_for_pack: BTreeMap<String, PackDeclaredCollectionStatus> = BTreeMap::new();
        for (path, raw_sdl) in &pack.sdl_files {
            let validated = declared_policies
                .validate_and_render_parsed(&pack.coordinate, raw_sdl)
                .with_context(|| {
                    format!(
                        "pack {} schema {path:?} could not be validated. Nothing was published",
                        pack.coordinate
                    )
                })?;
            if validated.parsed.is_empty() {
                return Err(SchemaInstallError::NoCollections.into());
            }
            for policy_name in &validated.referenced_policies {
                if let Some(policy) = declared_policies.get(policy_name) {
                    planned_policies
                        .entry(policy.expected_id.clone())
                        .or_insert_with(|| super::collection_policy::PlannedPolicyRegistration {
                            coordinate: pack.coordinate.clone(),
                            name: policy.name.clone(),
                            yaml: policy.yaml.clone(),
                            expected_id: policy.expected_id.clone(),
                        });
                }
            }
            let sdl = &validated.sdl;
            let parsed = validated.parsed;

            let mut file_seen = BTreeSet::new();
            let mut file_missing = Vec::new();
            let mut file_existing = Vec::new();
            let mut file_pending_entries: Vec<(String, String, bool)> = Vec::new();

            for collection in &parsed {
                if !file_seen.insert(collection.name.clone()) {
                    return Err(SchemaInstallError::RepeatedCollection {
                        collection: collection.name.clone(),
                    }
                    .into());
                }
                let is_runtime =
                    gents_store::schema::catalog::is_runtime_collection(&collection.name);
                if is_runtime {
                    return Err(CollectionOwnershipError::RuntimeCollision {
                        pack: pack.coordinate.clone(),
                        collection: collection.name.clone(),
                    }
                    .into());
                }

                let digest = collection_schema_contract_digest(&serde_json::to_value(collection)?)?;

                let (
                    live_state,
                    published_by_this_pack,
                    already_live_before_install,
                    published_by_other_pack_in_same_graph,
                    existing_owner,
                    conflict_detail,
                ) = if let Some(prev) = planned.get(&collection.name) {
                    file_existing.push(collection.name.clone());
                    let same_pack = prev.owner_pack == pack.coordinate;
                    if prev.schema_digest == digest {
                        let state = if prev.pack_owned {
                            LiveCollectionState::MatchingOwned
                        } else {
                            LiveCollectionState::MatchingExternal
                        };
                        (
                            state,
                            same_pack && !prev.already_live_before_install,
                            prev.already_live_before_install,
                            !same_pack,
                            String::new(),
                            String::new(),
                        )
                    } else {
                        let existing_owner = if prev.already_live_before_install {
                            existing_owner_label(&owners_by_collection, &collection.name)
                        } else {
                            format!("pack {} in this install graph", prev.owner_pack)
                        };
                        (
                            LiveCollectionState::Incompatible,
                            false,
                            prev.already_live_before_install,
                            !same_pack,
                            existing_owner,
                            "declared schema contract differs".to_owned(),
                        )
                    }
                } else if let Some(live) = access.collection_version(&collection.name).await? {
                    file_existing.push(collection.name.clone());
                    let existing_owner =
                        existing_owner_label(&owners_by_collection, &collection.name);
                    let compatible = if has_patches {
                        match gents_store::config_client::preview_client_schema_install(
                            access, sdl, true,
                        )
                        .await
                        {
                            Ok(_) => Ok(()),
                            Err(SchemaInstallError::MixedCollections { existing, missing }) => {
                                return Err(SchemaInstallError::MixedCollections {
                                    existing,
                                    missing,
                                }
                                .into());
                            }
                            Err(SchemaInstallError::Mismatch(mismatch))
                                if mismatch.collection != collection.name =>
                            {
                                Ok(())
                            }
                            Err(SchemaInstallError::FieldsPending {
                                collection: ref pending_col,
                                ..
                            }) if pending_col != &collection.name => Ok(()),
                            Err(error) => Err(error.to_string()),
                        }
                    } else {
                        let live_digest = collection_schema_contract_digest(&live)?;
                        if live_digest == digest {
                            Ok(())
                        } else {
                            let detail = match gents_store::config_client::preview_schema_install(
                                access, sdl,
                            )
                            .await
                            {
                                Err(SchemaInstallError::MixedCollections { existing, missing }) => {
                                    return Err(SchemaInstallError::MixedCollections {
                                        existing,
                                        missing,
                                    }
                                    .into());
                                }
                                Err(error) => error.to_string(),
                                Ok(_) => {
                                    "existing collection does not match requested schema".to_owned()
                                }
                            };
                            Err(detail)
                        }
                    };
                    match compatible {
                        Ok(()) => {
                            let state = if pack_owned_collections.contains(&collection.name) {
                                LiveCollectionState::MatchingOwned
                            } else {
                                LiveCollectionState::MatchingExternal
                            };
                            (state, false, true, false, existing_owner, String::new())
                        }
                        Err(detail) => (
                            LiveCollectionState::Incompatible,
                            false,
                            true,
                            false,
                            existing_owner,
                            detail,
                        ),
                    }
                } else {
                    file_missing.push(collection.name.clone());
                    (
                        LiveCollectionState::Missing,
                        true,
                        false,
                        false,
                        String::new(),
                        String::new(),
                    )
                };

                let previously_introduced_by_this_pack = existing_records
                    .get(&pack.coordinate)
                    .is_some_and(|entries| {
                        entries
                            .iter()
                            .any(|entry| entry.name == collection.name && entry.introduced_by_pack)
                    });

                match admit_collection(is_runtime, live_state) {
                    CollectionInstallOutcome::RefuseRuntime => {
                        return Err(CollectionOwnershipError::RuntimeCollision {
                            pack: pack.coordinate.clone(),
                            collection: collection.name.clone(),
                        }
                        .into());
                    }
                    CollectionInstallOutcome::RefuseIncompatible => {
                        return Err(CollectionOwnershipError::SchemaConflict {
                            pack: pack.coordinate.clone(),
                            collection: collection.name.clone(),
                            existing_owner,
                            detail: conflict_detail,
                        }
                        .into());
                    }
                    CollectionInstallOutcome::Publish => {
                        file_pending_entries.push((collection.name.clone(), digest.clone(), true));
                        created_collections.insert(collection.name.clone());
                        recorded_for_pack.entry(collection.name.clone()).or_insert(
                            RecordedCollection {
                                name: collection.name.clone(),
                                schema_digest: digest,
                                pack_owned: true,
                                introduced_by_pack: previously_introduced_by_this_pack,
                            },
                        );
                    }
                    CollectionInstallOutcome::ShareOwned => {
                        if !planned.contains_key(&collection.name) {
                            planned.insert(
                                collection.name.clone(),
                                PlannedCollectionEntry {
                                    schema_digest: digest.clone(),
                                    owner_pack: pack.coordinate.clone(),
                                    pack_owned: true,
                                    already_live_before_install: true,
                                },
                            );
                        }
                        if planned
                            .get(&collection.name)
                            .is_some_and(|entry| entry.already_live_before_install)
                        {
                            shared_collections.insert(collection.name.clone());
                        }
                        recorded_for_pack.entry(collection.name.clone()).or_insert(
                            RecordedCollection {
                                name: collection.name.clone(),
                                schema_digest: digest,
                                pack_owned: true,
                                introduced_by_pack: previously_introduced_by_this_pack,
                            },
                        );
                    }
                    CollectionInstallOutcome::ShareExternal => {
                        if !planned.contains_key(&collection.name) {
                            planned.insert(
                                collection.name.clone(),
                                PlannedCollectionEntry {
                                    schema_digest: digest.clone(),
                                    owner_pack: pack.coordinate.clone(),
                                    pack_owned: false,
                                    already_live_before_install: true,
                                },
                            );
                        }
                        shared_collections.insert(collection.name.clone());
                        recorded_for_pack.entry(collection.name.clone()).or_insert(
                            RecordedCollection {
                                name: collection.name.clone(),
                                schema_digest: digest,
                                pack_owned: false,
                                introduced_by_pack: false,
                            },
                        );
                    }
                }
                declared_for_pack.entry(collection.name.clone()).or_insert(
                    PackDeclaredCollectionStatus {
                        name: collection.name.clone(),
                        published_by_this_pack,
                        already_live_before_install,
                        published_by_other_pack_in_same_graph,
                    },
                );
            }

            if !gents_store::config_client::schema_request_admitted(
                !file_missing.is_empty(),
                !file_existing.is_empty(),
            ) {
                return Err(SchemaInstallError::MixedCollections {
                    existing: file_existing,
                    missing: file_missing,
                }
                .into());
            }

            let file_all_collections: Vec<String> = file_missing
                .iter()
                .chain(file_existing.iter())
                .cloned()
                .collect();
            schema_files.push(PlannedSchemaFile {
                coordinate: pack.coordinate.clone(),
                path: path.clone(),
                sdl: sdl.clone(),
                collections: file_all_collections,
                has_patches,
            });
            if !file_missing.is_empty() {
                for (name, digest, pack_owned) in file_pending_entries {
                    planned.insert(
                        name,
                        PlannedCollectionEntry {
                            schema_digest: digest,
                            owner_pack: pack.coordinate.clone(),
                            pack_owned,
                            already_live_before_install: false,
                        },
                    );
                }
                publications.push(PlannedSchemaPublication {
                    coordinate: pack.coordinate.clone(),
                    path: path.clone(),
                    sdl: sdl.clone(),
                    artifact_digest: gents_protocol::digest::sha256_digest(sdl.as_bytes()),
                    collections: file_missing,
                    has_patches,
                });
            }
        }

        for (path, raw) in &pack.patch_files {
            let (_, target_collection) =
                schema_phase::parse_and_validate_patch_targets(&pack.coordinate, path, raw)?;
            anyhow::ensure!(
                recorded_for_pack.contains_key(&target_collection),
                "pack {} schema patch {:?} targets collection {:?}, which this pack does not declare. Nothing was published",
                pack.coordinate,
                path,
                target_collection
            );
            patches.push(PlannedSchemaPatch {
                coordinate: pack.coordinate.clone(),
                path: path.clone(),
                raw: raw.clone(),
            });
        }

        pack_collections.insert(
            pack.coordinate.clone(),
            recorded_for_pack.into_values().collect(),
        );
        declared_collections.insert(
            pack.coordinate.clone(),
            declared_for_pack.into_values().collect(),
        );
    }

    Ok(PackGraphSchemaPlan {
        policies: planned_policies.into_values().collect(),
        publications,
        schema_files,
        patches,
        pack_collections,
        declared_collections,
        created_collections: created_collections.into_iter().collect(),
        shared_collections: shared_collections.into_iter().collect(),
    })
}

fn existing_owner_label(
    owners_by_collection: &BTreeMap<String, Vec<String>>,
    collection: &str,
) -> String {
    match owners_by_collection.get(collection) {
        Some(owners) if !owners.is_empty() => format!("installed pack(s) {}", owners.join(", ")),
        _ => "existing collection on this node".to_owned(),
    }
}

/// Validates and publishes every missing schema across `packs`. Refuses before
/// publishing anything if any pack fails validation, and rolls back any
/// collections published so far if a later publication fails.
pub async fn apply_pack_graph_schemas(
    access: &ConfigAccess,
    owner: &str,
    packs: &[PackSchemaInput],
) -> Result<AppliedPackGraphSchemas> {
    let plan = plan_pack_graph_schemas(access, owner, packs).await?;
    apply_planned_pack_graph_schemas(access, Some(owner), plan).await
}

pub(crate) fn reconcile_raced_publications(
    plan: &mut PackGraphSchemaPlan,
    raced_collections: &BTreeSet<String>,
    live_records: &BTreeMap<String, Vec<RecordedCollection>>,
) {
    if raced_collections.is_empty() {
        return;
    }
    let live_pack_owned: BTreeSet<&str> = live_records
        .values()
        .flatten()
        .filter(|entry| entry.pack_owned)
        .map(|entry| entry.name.as_str())
        .collect();
    for entries in plan.declared_collections.values_mut() {
        for entry in entries {
            if raced_collections.contains(&entry.name) {
                entry.published_by_this_pack = false;
                entry.already_live_before_install = true;
            }
        }
    }
    for (coordinate, entries) in &mut plan.pack_collections {
        for entry in entries {
            if raced_collections.contains(&entry.name) {
                let same_pack_introduced = live_records.get(coordinate).is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row.name == entry.name && row.introduced_by_pack)
                });
                entry.introduced_by_pack = same_pack_introduced;
                entry.pack_owned =
                    same_pack_introduced || live_pack_owned.contains(entry.name.as_str());
            }
        }
    }
    plan.created_collections
        .retain(|name| !raced_collections.contains(name));
    let mut shared: BTreeSet<String> = plan.shared_collections.iter().cloned().collect();
    shared.extend(raced_collections.iter().cloned());
    plan.shared_collections = shared.into_iter().collect();
}

pub(crate) async fn apply_planned_pack_graph_schemas(
    access: &ConfigAccess,
    owner: Option<&str>,
    mut plan: PackGraphSchemaPlan,
) -> Result<AppliedPackGraphSchemas> {
    let mut registered_policies = Vec::new();
    for policy in &plan.policies {
        let registered = access
            .ensure_document_policy_for_owner(&policy.yaml, owner)
            .await
            .with_context(|| {
                format!(
                    "registering pack {} document policy {:?}",
                    policy.coordinate, policy.name
                )
            })?;
        if !registered.eq_ignore_ascii_case(&policy.expected_id) {
            return Err(
                super::collection_policy::CollectionPolicyError::RegisteredIdMismatch {
                    pack: policy.coordinate.clone(),
                    name: policy.name.clone(),
                    expected: policy.expected_id.clone(),
                    actual: registered,
                }
                .into(),
            );
        }
        registered_policies.push(RegisteredPolicy {
            pack: policy.coordinate.clone(),
            name: policy.name.clone(),
            id: registered,
        });
    }
    let mut published_collections = Vec::new();
    let mut actually_published_by_pack: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut raced_collections = BTreeSet::new();
    for publication in &plan.publications {
        let sdl = &publication.sdl;
        let digest = &publication.artifact_digest;
        let applied = if publication.has_patches {
            gents_store::config_client::apply_client_schema_install(access, sdl, digest, true).await
        } else {
            gents_store::config_client::apply_schema_install(access, sdl, digest).await
        };
        let receipt = match applied {
            Ok(receipt) => receipt,
            Err(error) => {
                if let Err(rollback_err) =
                    rollback_published_collections(access, &published_collections).await
                {
                    tracing::warn!(
                        error = %gents_protocol::error_chain::ErrorChain(rollback_err.as_ref()),
                        collections = ?published_collections,
                        "failed to roll back newly published pack collections after schema error"
                    );
                }
                return Err(anyhow::Error::new(error).context(format!(
                    "publishing pack {} schema {:?}",
                    publication.coordinate, publication.path
                )));
            }
        };
        if receipt.requires_publication {
            published_collections.extend(publication.collections.iter().cloned());
            actually_published_by_pack
                .entry(publication.coordinate.clone())
                .or_default()
                .extend(publication.collections.iter().cloned());
        } else {
            raced_collections.extend(publication.collections.iter().cloned());
        }
    }
    for (coordinate, cols) in &actually_published_by_pack {
        if let Some(entries) = plan.pack_collections.get_mut(coordinate) {
            for entry in entries {
                if cols.contains(&entry.name) {
                    entry.introduced_by_pack = true;
                }
            }
        }
    }
    if !raced_collections.is_empty() {
        let live_records = match owner {
            Some(owner) => list_pack_collection_records(access, owner).await?,
            None => BTreeMap::new(),
        };
        reconcile_raced_publications(&mut plan, &raced_collections, &live_records);
    }
    let mut patch_results = Vec::new();
    for patch in &plan.patches {
        match schema_phase::apply_patch_raw(access, &patch.path, &patch.raw).await {
            Ok(result) => patch_results.push(result),
            Err(error) => {
                if let Err(rollback_err) =
                    rollback_published_collections(access, &published_collections).await
                {
                    tracing::warn!(
                        error = %gents_protocol::error_chain::ErrorChain(rollback_err.as_ref()),
                        collections = ?published_collections,
                        "failed to roll back newly published pack collections after patch error"
                    );
                }
                return Err(error.context(format!(
                    "applying pack {} schema patch {:?}",
                    patch.coordinate, patch.path
                )));
            }
        }
    }
    if !plan.patches.is_empty() {
        for file in &plan.schema_files {
            if !file.has_patches {
                continue;
            }
            let check =
                gents_store::config_client::preview_client_schema_install(access, &file.sdl, true)
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|preview| {
                        preview.require_satisfied().with_context(|| {
                            format!(
                                "pack {} schema series did not satisfy {:?}",
                                file.coordinate, file.path
                            )
                        })
                    });
            if let Err(error) = check {
                if let Err(rollback_err) =
                    rollback_published_collections(access, &published_collections).await
                {
                    tracing::warn!(
                        error = %gents_protocol::error_chain::ErrorChain(rollback_err.as_ref()),
                        collections = ?published_collections,
                        "failed to roll back newly published pack collections after post-patch check error"
                    );
                }
                return Err(error);
            }
        }
    }
    let phase = if plan.schema_files.is_empty() && patch_results.is_empty() {
        None
    } else {
        let schema_files = plan
            .schema_files
            .iter()
            .map(|file| {
                let status = if file
                    .collections
                    .iter()
                    .any(|c| published_collections.contains(c))
                {
                    "applied"
                } else {
                    "already_exists"
                };
                SchemaApplyFileResult {
                    path: file.path.clone(),
                    status,
                    collections: file.collections.clone(),
                }
            })
            .collect();
        Some(PackSchemaPhase {
            status: "schema_applied",
            root: plan
                .schema_files
                .first()
                .map(|file| file.coordinate.clone())
                .or_else(|| plan.patches.first().map(|p| p.coordinate.clone()))
                .unwrap_or_default(),
            schema_files,
            patch_files: patch_results,
            registered_policies,
        })
    };
    Ok(AppliedPackGraphSchemas {
        published_collections,
        plan,
        phase,
        owner: owner.map(ToOwned::to_owned),
    })
}

/// Whether a [`CollectionUser`] is another installed pack declaring the
/// collection or a node document / relation / pairing using it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionUserKind {
    InstalledPack,
    NodeDocument,
}

/// One thing that names an application collection, and the call that releases it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollectionUser {
    #[serde(skip_serializing)]
    pub kind: CollectionUserKind,
    pub user: String,
    pub release_with: String,
}

const PAIRINGS: [&str; 3] = [
    "PeerPairingDesired",
    "DataPlanePairingDesired",
    "PeerPairingApplied",
];

/// Everything `access` can see on node `node_did` that names application
/// collection `name`: datastore surface entries, the pages granted those
/// surfaces, event sources, installed packs declaring it, and P2P pairings
/// that replicate it. Empty means nothing does.
pub async fn application_collection_users(
    access: &ConfigAccess,
    home: Option<&Path>,
    node_did: &str,
    name: &str,
    ignoring_pack: Option<&str>,
) -> Result<Vec<CollectionUser>> {
    let (surfaces, sources, pages, pairings) = access
        .transact_readonly("collection_use.read", |txn| {
            Box::pin(async move {
                let gents_documents::ApplicationCollectionUsers {
                    surfaces,
                    sources,
                    pages,
                } = ConfigReferences::load_in_txn(txn, node_did)
                    .await?
                    .application_collection_users(name)?;
                let mut pairings = Vec::new();
                for pairing in PAIRINGS {
                    let response = txn
                        .execute(&format!("{{ {pairing} {{ peer_id collections }} }}"))
                        .await?;
                    for row in response["data"][pairing]
                        .as_array()
                        .with_context(|| format!("{pairing} query did not return rows"))?
                    {
                        let replicated = row["collections"]
                            .as_array()
                            .is_some_and(|names| names.iter().any(|value| value == name));
                        if replicated {
                            pairings.push(row["peer_id"].as_str().unwrap_or_default().to_owned());
                        }
                    }
                }
                pairings.sort();
                pairings.dedup();
                anyhow::Ok((surfaces, sources, pages, pairings))
            })
        })
        .await?;

    let installed_records = list_pack_collection_records(access, node_did).await?;
    let installed_digests: BTreeMap<String, String> =
        gents_documents::views::packs::list_installed_packs(access, node_did)
            .await?
            .into_iter()
            .filter(|pack| Some(pack.coordinate.as_str()) != ignoring_pack)
            .map(|pack| (pack.coordinate, pack.digest))
            .collect();

    let mut users = Vec::new();
    let mut recorded_pack_coordinates = BTreeSet::new();
    let mut pack_users: BTreeMap<String, Option<String>> = BTreeMap::new();

    for (coordinate, collections) in &installed_records {
        if Some(coordinate.as_str()) == ignoring_pack {
            continue;
        }
        if !collections.is_empty() {
            recorded_pack_coordinates.insert(coordinate.clone());
            if collections.iter().any(|entry| entry.name == name) {
                pack_users.insert(coordinate.clone(), None);
            }
        }
    }

    if let Some(home) = home {
        let home = home.to_owned();
        let fallback_packs: BTreeMap<String, String> = installed_digests
            .into_iter()
            .filter(|(coordinate, _)| !recorded_pack_coordinates.contains(coordinate))
            .collect();
        let recorded_already = recorded_pack_coordinates.clone();
        let name = name.to_owned();
        let ignored = ignoring_pack.map(str::to_owned);
        let packs = nuclei::task::spawn_blocking(move || {
            let mut declared_in = fallback_packs;
            for record in super::list_readable_home_installs(&home)? {
                if Some(&record.coordinate) == ignored.as_ref() {
                    continue;
                }
                if !recorded_already.contains(&record.coordinate) {
                    declared_in
                        .entry(record.coordinate)
                        .or_insert(record.digest);
                }
            }
            let mut packs = Vec::new();
            for (coordinate, digest) in &declared_in {
                match super::declared_collections(&home, digest) {
                    Ok(declared) if declared.contains(&name) => {
                        packs.push((coordinate.clone(), None));
                    }
                    Ok(_) => {}
                    Err(error) => packs.push((coordinate.clone(), Some(format!("{error:#}")))),
                }
            }
            anyhow::Ok(packs)
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("reading installed pack declarations: {error}"))??;
        for (coordinate, unreadable) in packs {
            pack_users.entry(coordinate).or_insert(unreadable);
        }
    }

    for (page_id, grants) in pages {
        users.push(CollectionUser {
            kind: CollectionUserKind::NodeDocument,
            user: format!("page page/{page_id} data grant ({})", grants.join(", ")),
            release_with: format!(
                r#"config ["cleanup","preview","--target","page={page_id}"], or update the page to drop those data grants"#
            ),
        });
    }

    for (coordinate, unreadable) in pack_users {
        users.push(CollectionUser {
            kind: CollectionUserKind::InstalledPack,
            user: match unreadable {
                None => format!("installed pack {coordinate} declares it"),
                Some(reason) => format!(
                    "installed pack {coordinate}: its declared collections cannot be read ({reason})"
                ),
            },
            release_with: match coordinate
                .strip_prefix(gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE)
                .and_then(|name| name.strip_prefix('/'))
            {
                Some(source) => format!(
                    r#"config ["source","update","{source}"] with a spec.data.collections that no longer names it, then rebuild and install with ["source","build","{source}"] and ["source","install","{source}"]"#
                ),
                None => format!(
                    r#"config ["pack","remove","{coordinate}","--with-collections"]"#
                ),
            },
        });
    }

    for (surface, tools) in surfaces {
        users.push(CollectionUser {
            kind: CollectionUserKind::NodeDocument,
            user: format!("datastore surface {surface:?} entries {tools:?}"),
            release_with: format!(
                r#"config ["cleanup","preview","--target","datastore={surface}"], or update the surface to drop those entries"#
            ),
        });
    }
    for source in sources {
        users.push(CollectionUser {
            kind: CollectionUserKind::NodeDocument,
            user: format!("event source {source:?}"),
            release_with: format!(
                r#"config ["cleanup","preview","--target","event-source={source}"]"#
            ),
        });
    }
    for peer in pairings {
        users.push(CollectionUser {
            kind: CollectionUserKind::NodeDocument,
            user: format!("P2P pairing with peer {peer:?} replicates it"),
            release_with: r#"p2p ["help"]: end the pairing or stop replicating the collection"#
                .to_owned(),
        });
    }
    Ok(users)
}

/// The collections of one installed pack: the ones its SDL declares and the
/// ones it holds pack-managed ownership over (`created` / co-owned).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackCollections {
    pub coordinate: String,
    pub declared: BTreeSet<String>,
    pub created: BTreeSet<String>,
}

/// Reads the declared and pack-owned collections of `coordinate` from its
/// `PackInstallation.collections` record on `access`, falling back to its
/// archive and `HomePackInstall::created_collections` under `home` when no
/// `PackInstallation.collections` entries were recorded.
pub async fn pack_collections(
    access: &ConfigAccess,
    home: Option<&Path>,
    node_did: &str,
    coordinate: &str,
) -> Result<PackCollections> {
    let installed = gents_documents::views::packs::list_installed_packs(access, node_did)
        .await?
        .into_iter()
        .find(|pack| pack.coordinate == coordinate)
        .with_context(|| format!("{coordinate} is not installed; see pack list"))?;
    let records = list_pack_collection_records(access, node_did).await?;
    if let Some(entries) = records.get(coordinate) {
        if !entries.is_empty() {
            let declared = entries.iter().map(|entry| entry.name.clone()).collect();
            let created = entries
                .iter()
                .filter(|entry| entry.pack_owned)
                .map(|entry| entry.name.clone())
                .collect();
            return Ok(PackCollections {
                coordinate: coordinate.to_owned(),
                declared,
                created,
            });
        }
    }
    let Some(home) = home else {
        return Ok(PackCollections {
            coordinate: coordinate.to_owned(),
            declared: BTreeSet::new(),
            created: BTreeSet::new(),
        });
    };
    let home = home.to_owned();
    let coordinate = coordinate.to_owned();
    let digest = installed.digest;
    nuclei::task::spawn_blocking(move || {
        let declared = super::declared_collections(&home, &digest)?;
        let created = super::read_home_install(&home, &coordinate)?
            .map(|record| record.created_collections.into_iter().collect())
            .unwrap_or_default();
        Ok(PackCollections {
            coordinate,
            declared,
            created,
        })
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("reading the pack's declared collections: {error}"))?
}

/// What removing a pack with its collections does to one collection it
/// declares: removed with `documents` documents, or kept for `kept_for`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollectionCleanupPlan {
    pub collection: String,
    pub removable: bool,
    pub documents: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept_for: Vec<CollectionUser>,
}

/// What became of one collection a removed pack declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollectionCleanup {
    pub collection: String,
    pub removed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_removed: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept_for: Vec<CollectionUser>,
}

fn relation_target(field: &serde_json::Value) -> Option<String> {
    match serde_json::from_value::<schema::FieldKind>(field.get("Kind")?.clone()).ok()? {
        schema::FieldKind::Relation { collection_id, .. } => Some(collection_id),
        schema::FieldKind::Named { name, .. } => Some(name),
        _ => None,
    }
}

/// Every refusal condition for removing the existing application collections
/// `pack` declares, decided through `removal_decision`.
pub async fn collection_cleanup_plan(
    access: &ConfigAccess,
    home: Option<&Path>,
    node_did: &str,
    pack: &PackCollections,
) -> Result<Vec<CollectionCleanupPlan>> {
    let existing = access.collection_names().await?;
    let mut plan = Vec::new();
    for collection in &pack.declared {
        let is_runtime = gents_store::schema::catalog::is_runtime_collection(collection);
        let exists_on_node = existing.contains(collection);
        let pack_owned = pack.created.contains(collection);
        if matches!(
            removal_decision(true, is_runtime, exists_on_node, pack_owned, false, false),
            CollectionRemovalOutcome::SkipRuntime | CollectionRemovalOutcome::SkipAbsent
        ) {
            continue;
        }
        let mut kept_for = Vec::new();
        if !pack_owned {
            kept_for.push(CollectionUser {
                kind: CollectionUserKind::NodeDocument,
                user: format!(
                    "installing {} did not create it: it was already on the node, or the install left no record of creating it",
                    pack.coordinate
                ),
                release_with: format!(r#"schema ["collection","preview","remove","{collection}"]"#),
            });
        }
        let users = application_collection_users(
            access,
            home,
            node_did,
            collection,
            Some(&pack.coordinate),
        )
        .await?;
        let other_pack_users = users
            .iter()
            .any(|user| user.kind == CollectionUserKind::InstalledPack);
        let other_node_users = users
            .iter()
            .any(|user| user.kind == CollectionUserKind::NodeDocument);
        kept_for.extend(users);
        let outcome = removal_decision(
            true,
            is_runtime,
            exists_on_node,
            pack_owned,
            other_pack_users,
            other_node_users,
        );
        let rows = access
            .execute(&format!("{{ {collection} {{ _docID }} }}"))
            .await?;
        let documents = rows["data"][collection]
            .as_array()
            .context("document count query did not return rows")?
            .len();
        plan.push(CollectionCleanupPlan {
            collection: collection.clone(),
            removable: outcome == CollectionRemovalOutcome::EligibleForCleanup,
            documents,
            kept_for,
        });
    }
    let versions = access.collection_versions().await?;
    let names_of = |target: &str| -> Vec<&str> {
        versions
            .iter()
            .filter(|version| {
                ["CollectionID", "VersionID", "Name"]
                    .iter()
                    .any(|key| version[*key].as_str() == Some(target))
            })
            .filter_map(|version| version["Name"].as_str())
            .collect()
    };
    let relations: Vec<(&str, &str, Vec<&str>)> = versions
        .iter()
        .flat_map(|version| {
            let holder = version["Name"].as_str().unwrap_or_default();
            version["Fields"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |field| {
                    Some((
                        holder,
                        field["Name"].as_str().unwrap_or_default(),
                        relation_target(field)?,
                    ))
                })
        })
        .map(|(holder, field, target)| (holder, field, names_of(&target)))
        .collect();
    loop {
        let staying = |name: &str| {
            !plan
                .iter()
                .any(|entry| entry.removable && entry.collection == name)
        };
        let held: Vec<(usize, CollectionUser)> = plan
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.removable)
            .filter_map(|(index, entry)| {
                let (holder, field, _) = relations.iter().find(|(holder, _, targets)| {
                    *holder != entry.collection
                        && staying(holder)
                        && targets.contains(&entry.collection.as_str())
                })?;
                Some((
                    index,
                    CollectionUser {
                        kind: CollectionUserKind::NodeDocument,
                        user: format!("collection {holder} field {field:?} relates to it"),
                        release_with: format!(
                            r#"schema ["collection","preview","remove","{holder}"]"#
                        ),
                    },
                ))
            })
            .collect();
        if held.is_empty() {
            break;
        }
        for (index, user) in held {
            plan[index].removable = false;
            plan[index].kept_for.push(user);
        }
    }
    Ok(plan)
}

/// Empties and removes each collection [`collection_cleanup_plan`] finds
/// removable, as the actor of `access`; the rest are kept and reported with
/// what keeps them.
pub async fn remove_unused_collections(
    access: &ConfigAccess,
    home: Option<&Path>,
    node_did: &str,
    pack: &PackCollections,
) -> Result<Vec<CollectionCleanup>> {
    let plan = collection_cleanup_plan(access, home, node_did, pack).await?;
    let removable: Vec<String> = plan
        .iter()
        .filter(|entry| entry.removable)
        .map(|entry| entry.collection.clone())
        .collect();
    for collection in &removable {
        access.truncate_collection(collection).await?;
    }
    if !removable.is_empty() {
        access.remove_collections(&removable).await?;
    }
    Ok(plan
        .into_iter()
        .map(|entry| CollectionCleanup {
            collection: entry.collection,
            removed: entry.removable,
            documents_removed: entry.removable.then_some(entry.documents),
            kept_for: entry.kept_for,
        })
        .collect())
}

#[cfg(test)]
mod tests;
