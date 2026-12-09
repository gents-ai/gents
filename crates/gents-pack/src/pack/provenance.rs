use anyhow::{Context, Result};

use super::PackManifest;
use gents_documents::PackConfig;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

const PACK_ORIGIN_PREFIX: &str = "gents:pack:";

fn is_coordinate(value: &str) -> bool {
    value.split_once('/').is_some_and(|(namespace, name)| {
        gents_documents::pack_spec::is_valid_pack_name(namespace)
            && gents_documents::pack_spec::is_valid_pack_name(name)
    })
}

pub fn pack_origin_tag(coordinate: &str) -> Result<String> {
    anyhow::ensure!(
        is_coordinate(coordinate),
        "pack origin requires a namespace/name coordinate"
    );
    Ok(format!("{PACK_ORIGIN_PREFIX}{coordinate}"))
}

/// Why a configuration document's pack origin cannot be read or does not
/// belong to the pack acting on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackOriginError {
    /// Lean `pack_document_unqualified_origin_refused`: a bare name cannot
    /// be told apart from the same name under another namespace.
    #[error(
        "this document carries the pack origin {origin:?}: an earlier Gents tagged pack documents \
         with the bare pack name, and this version requires a namespace/name coordinate, so it \
         cannot update, reinstall or remove the documents of a pack installed that way. To start \
         this node's packs fresh, reset its home (`gents runtime desktop reset` previews the reset \
         and backs the home up) or set up a new home, then install the pack again"
    )]
    Unqualified { origin: String },
    #[error("configuration document carries more than one pack origin")]
    Multiple,
    #[error("configuration document belongs to pack {origin:?}, not {coordinate:?}")]
    Foreign { origin: String, coordinate: String },
}

pub fn pack_origin_from_tags(tags: &[String]) -> Result<Option<&str>, PackOriginError> {
    let mut origins = tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(PACK_ORIGIN_PREFIX));
    let origin = origins.next();
    if origins.next().is_some() {
        return Err(PackOriginError::Multiple);
    }
    if let Some(origin) = origin {
        if !is_coordinate(origin) {
            return Err(PackOriginError::Unqualified {
                origin: origin.to_owned(),
            });
        }
    }
    Ok(origin)
}

pub(super) fn ensure_origin_owned(
    tags: &[String],
    coordinate: &str,
) -> Result<(), PackOriginError> {
    if let Some(origin) = pack_origin_from_tags(tags)? {
        if origin != coordinate {
            return Err(PackOriginError::Foreign {
                origin: origin.to_owned(),
                coordinate: coordinate.to_owned(),
            });
        }
    }
    Ok(())
}

pub(super) async fn apply_pack_documents(
    access: &ConfigAccess,
    owner: &str,
    pack: &super::installation::PackIdentity,
    config: &PackConfig,
    policy: super::installation::DriftPolicy,
    expected: Vec<gents_documents::DesiredStateExpectation>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<super::installation::InstallReport> {
    let documents = super::installation::installable_documents(config)?;
    let guard = gents_documents::DesiredStateApplyPlan::new(Vec::new())?.with_expected(expected)?;
    let policy = super::DocumentGraphPolicy {
        drift: policy,
        profiles: profile_policy,
    };
    // The callback re-reads its expectations and re-plans the install inside
    // the transaction, so a confirmed conflict re-plans and re-signs it.
    access
        .transact_signed_conflict_rebuild("pack.documents.install", |txn| {
            let documents = documents.clone();
            let guard = &guard;
            Box::pin(async move {
                install_documents_in_txn(txn, owner, pack, documents, guard, policy)
                    .await
                    .map_err(super::PackChangeError::into_anyhow)
            })
        })
        .await
}

/// [`apply_pack_documents`] for a pack that ships plugins. An owned task
/// stages them into the node's home, lists them on the pack's record and
/// settles the stage once the transaction's outcome is known, so a caller
/// that stops waiting cannot restore the records of a commit that landed. The
/// stage stays published unless the transaction is confirmed rejected.
///
/// With `held_user` the User's held key approves the install in a transaction
/// of the node's own store, the only one that can stage the delete roots of a
/// data plugin; without it the install is signed through `target.access`.
pub(super) async fn apply_pack_documents_with_plugins(
    target: &super::InstallTarget<'_>,
    pack: &super::installation::PackIdentity,
    config: &PackConfig,
    input: crate::plugin::install::PluginStageInput,
    consent: bool,
    policy: super::DocumentGraphPolicy,
    held_user: Option<super::plugin_wire::HeldUser>,
) -> Result<
    (
        super::installation::InstallReport,
        Vec<crate::plugin::store::InstalledPlugin>,
    ),
    super::PackChangeError,
> {
    let writer = target
        .plugin_home
        .cloned()
        .context("pack plugins require the node's local plugin home")?;
    let access = target.access.clone();
    let mut install = StagedInstall {
        owner: target.owner.to_owned(),
        pack: pack.clone(),
        documents: super::installation::installable_documents(config)?,
        guard: gents_documents::DesiredStateApplyPlan::new(Vec::new())?,
        policy,
        previous: Vec::new(),
        installed: Vec::new(),
    };
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome: Result<
            (
                super::installation::InstallReport,
                Vec<crate::plugin::store::InstalledPlugin>,
            ),
            super::PackChangeError,
        > = async move {
            let approval = match held_user {
                Some(held_user) => {
                    Some(held_user_approval(&held_user, &access, writer.home(), &install).await?)
                }
                None => None,
            };
            let staged = crate::plugin::install::stage_pack_graph(
                &writer,
                vec![input],
                consent,
                &install.owner,
                gents_store::drop_cleanup::DropCleanup::for_access(&access),
            )
            .await?;
            #[cfg(test)]
            let pause = super::installation::InstallationPause::claim(std::iter::once(
                install.pack.coordinate.clone(),
            ));
            #[cfg(test)]
            if let Some(pause) = &pause {
                pause.hold().await;
            }
            let plugins = staged.installed.clone();
            install.pack.plugins = plugins
                .iter()
                .map(|plugin| super::installation::InstalledPackPlugin {
                    name: plugin.name.clone(),
                    digest: plugin.digest.clone(),
                })
                .collect();
            install.previous = crate::plugin::store::projected_plugins(&staged.previous_plugins());
            install.installed = crate::plugin::store::projected_plugins(&plugins);
            let install = &install;
            let result = match approval {
                Some((scope, approver)) => access
                    .transact_verified_pack_with_approver(
                        "pack.documents.install",
                        scope,
                        approver,
                        |txn| {
                            Box::pin(
                                async move { install.apply(txn.approved_interpreter()?).await },
                            )
                        },
                    )
                    .await
                    .map_err(|failure| (failure.error, failure.unconfirmed)),
                None => access
                    .transact_signed_conflict_rebuild_with_finality(
                        "pack.documents.install",
                        |txn| Box::pin(install.apply(txn)),
                    )
                    .await
                    .map_err(|failure| (failure.error, failure.unconfirmed)),
            };
            let rejected = matches!(&result, Err((_, false)));
            let finished = staged.finish(!rejected).await;
            #[cfg(test)]
            if let Some(pause) = &pause {
                pause.completed.notify_one();
            }
            match (result, finished) {
                (Ok(report), Ok(())) => Ok((report, plugins)),
                (Ok(_), Err(cleanup)) => Err(cleanup
                    .context("plugin store cleanup failed after committed pack transaction")
                    .into()),
                (Err((error, _)), Err(cleanup)) => Err(error
                    .into_anyhow()
                    .context(format!("plugin store cleanup failed: {cleanup:#}"))
                    .into()),
                (Err((error, _)), Ok(())) => Err(error.after_plugin_stage(rejected)),
            }
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx.await.map_err(|_| {
        super::PackChangeError::from(anyhow::anyhow!(
            "owned pack installation task did not complete"
        ))
    })?
}

async fn held_user_approval(
    held_user: &super::plugin_wire::HeldUser,
    access: &ConfigAccess,
    home: &std::path::Path,
    install: &StagedInstall,
) -> Result<(
    gents_store::config_client::PackApprovalScope,
    std::sync::Arc<dyn gents_store::config_client::PackEffectApprover>,
)> {
    let client = held_user.identity(home).await?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(client.did()),
        "installing pack plugins requires the held User identity selected by the local transaction"
    );
    super::plugin_wire::held_user_approval(
        client.as_ref(),
        &install.owner,
        vec![install.pack.digest.clone()],
    )
}

/// A pack's documents and the plugin records staged for them, applied as one
/// transaction.
struct StagedInstall {
    owner: String,
    pack: super::installation::PackIdentity,
    documents: Vec<gents_documents::DesiredStateApplyDocument>,
    guard: gents_documents::DesiredStateApplyPlan,
    policy: super::DocumentGraphPolicy,
    previous: Vec<gents_store::local::ProjectedPlugin>,
    installed: Vec<gents_store::local::ProjectedPlugin>,
}

impl StagedInstall {
    async fn apply(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    ) -> Result<super::installation::InstallReport, super::PackChangeError> {
        txn.stage_plugin_delete_roots(&self.previous, &self.installed)
            .await?;
        install_documents_in_txn(
            txn,
            &self.owner,
            &self.pack,
            self.documents.clone(),
            &self.guard,
            self.policy,
        )
        .await
    }
}

async fn install_documents_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    pack: &super::installation::PackIdentity,
    documents: Vec<gents_documents::DesiredStateApplyDocument>,
    guard: &gents_documents::DesiredStateApplyPlan,
    policy: super::DocumentGraphPolicy,
) -> Result<super::installation::InstallReport, super::PackChangeError> {
    gents_documents::apply_desired_state_plan(txn, guard, policy.profiles).await?;
    let report = super::installation::install_in_txn(
        txn,
        owner,
        pack,
        documents,
        policy,
        None,
        &super::installation::StageRecord::default(),
    )
    .await?;
    super::installation::validate_plugin_replacements_in_txn(
        txn,
        owner,
        std::slice::from_ref(pack),
    )
    .await?;
    Ok(report)
}

pub(crate) async fn prepare_pack_plan_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    documents: &[gents_documents::DesiredStateApplyDocument],
) -> Result<gents_documents::DesiredStateApplyPlan> {
    let mut prepared = Vec::with_capacity(documents.len());
    for authored in documents {
        let mut document = authored.clone();
        let owner = document.add["node_did"]
            .as_str()
            .context("pack document is missing owner")?;
        let id = document.add[document.collection.unique_field()]
            .as_str()
            .context("pack document is missing logical ID")?;
        if let Some((_, live)) =
            gents_documents::read_desired_state_record_in_txn(txn, document.collection, owner, id)
                .await?
        {
            merge_tags(&mut document.update, &live)?;
        }
        prepared.push(document);
    }
    gents_documents::DesiredStateApplyPlan::new(prepared)
}

pub fn pack_document_digests(
    config: &gents_documents::PackConfig,
) -> Result<std::collections::BTreeMap<(String, String), String>> {
    let plan = gents_documents::DesiredStateApplyPlan::from_pack_config(config)?;
    plan.documents()
        .iter()
        .map(|document| {
            let id = document.add[document.collection.unique_field()]
                .as_str()
                .context("configuration logical ID missing")?
                .to_owned();
            Ok((
                (document.collection.graphql_type().to_owned(), id),
                pack_artifact_document_digest(&document.add)?,
            ))
        })
        .collect()
}

pub(crate) fn pack_artifact_document_digest(value: &serde_json::Value) -> Result<String> {
    let mut canonical = value.clone();
    canonical
        .as_object_mut()
        .context("pack document must be an object")?
        .remove("tags");
    gents_documents::desired_state_document_digest(&canonical)
}

fn merge_tags(desired: &mut serde_json::Value, live: &serde_json::Value) -> Result<()> {
    let Some(desired_tags) = desired.get_mut("tags") else {
        return Ok(());
    };
    let mut merged = desired_tags
        .as_array()
        .context("pack document tags must be an array")?
        .clone();
    let desired_strings = merged
        .iter()
        .map(|tag| {
            tag.as_str()
                .map(ToOwned::to_owned)
                .context("pack document tag must be a string")
        })
        .collect::<Result<Vec<_>>>()?;
    let desired_origin = pack_origin_from_tags(&desired_strings)?
        .context("prepared pack document is missing its origin tag")?;
    let live_strings = live
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|tag| {
            tag.as_str()
                .map(ToOwned::to_owned)
                .context("live document tag must be a string")
        })
        .collect::<Result<Vec<_>>>()?;
    ensure_origin_owned(&live_strings, desired_origin)?;
    for tag in live
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if !merged.contains(tag) {
            merged.push(tag.clone());
        }
    }
    merged.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    *desired_tags = serde_json::Value::Array(merged);
    Ok(())
}

pub(super) fn stamp_pack_origin(
    manifest: &PackManifest,
    config: &PackConfig,
) -> Result<PackConfig> {
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let origin = pack_origin_tag(&coordinate)?;
    let mut value = serde_json::to_value(config)?;
    let root = value
        .as_object_mut()
        .context("pack config must be an object")?;
    for collection in Collection::ALL {
        if collection == Collection::Node
            || matches!(
                collection,
                Collection::InferenceBackend
                    | Collection::InferenceProfile
                    | Collection::InferenceSampling
                    | Collection::InferenceExecution
                    | Collection::InferenceRetryPolicy
            )
        {
            continue;
        }
        let Some(field) = collection.dir_name() else {
            continue;
        };
        let (fields, _) = gents_documents::config_projection(collection, None)?;
        if !fields.contains(&"tags") {
            continue;
        }
        for document in root
            .get_mut(field)
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let object = document
                .as_object_mut()
                .with_context(|| format!("{field} pack document must be an object"))?;
            let mut tags = object
                .remove("tags")
                .filter(|value| !value.is_null())
                .map(serde_json::from_value::<Vec<String>>)
                .transpose()?
                .unwrap_or_default();
            if let Some(authored_origin) = pack_origin_from_tags(&tags)? {
                anyhow::ensure!(
                    authored_origin == coordinate,
                    "pack {} document carries origin for another pack {authored_origin:?}",
                    coordinate
                );
            }
            if !tags.iter().any(|tag| tag == &origin) {
                tags.push(origin.clone());
            }
            tags.sort();
            tags.dedup();
            object.insert("tags".to_owned(), serde_json::to_value(tags)?);
        }
    }
    serde_json::from_value(value).context("decoding provenance-stamped pack configuration")
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pack_origins_require_a_full_coordinate() {
        let bare = pack_origin_from_tags(&["gents:pack:game".into()]).unwrap_err();
        assert_eq!(
            bare,
            PackOriginError::Unqualified {
                origin: "game".into()
            }
        );
        let message = bare.to_string();
        for needle in [
            "namespace/name",
            "gents runtime desktop reset",
            "install the pack again",
        ] {
            assert!(message.contains(needle), "{message}");
        }
        let tags = ["gents:pack:example/game".into()];
        assert_eq!(pack_origin_from_tags(&tags).unwrap(), Some("example/game"));
    }

    #[test]
    fn document_ownership_matches_executable_model() {
        use gents_lean_vocab::families::contracts_pack_installation_ownership as family;

        family::replay(|i| {
            let coordinate = i.coordinate.as_str();
            let tags: Vec<String> = i
                .origin
                .iter()
                .map(|value| format!("gents:pack:{value}"))
                .collect();
            let mut desired = json!({ "tags": [format!("gents:pack:{coordinate}")] });
            let live = json!({ "tags": tags });
            family::OwnershipObservation {
                allowed: merge_tags(&mut desired, &live).is_ok(),
                removal_allowed: ensure_origin_owned(&tags, coordinate).is_ok(),
            }
        });
    }
}
