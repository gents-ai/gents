use futures::future::BoxFuture;
use gents_documents::{read_desired_state_record_in_txn, write_tools_document_in_txn, Tools};
use gents_store::collection::Collection;
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, TransactionFailure, TransactionFinalityError,
};
use serde_json::Value;

use super::{read_record, InstalledPackPlugin, PackIdentity};

#[derive(Debug, thiserror::Error)]
pub(super) enum PinMigrationError {
    #[error("pin migration needs an installed pack to replace")]
    PreviousInstallationMissing,
    #[error("the installed pack changed during pin preparation")]
    InstallationChanged,
    #[error("Tools {0:?} was named more than once")]
    Duplicate(String),
    #[error("Tools {0:?} is missing or the installer cannot read it")]
    ToolsMissing(String),
    #[error("Tools {0:?} has no exact pin to a replaced plugin from this pack")]
    MatchingPinMissing(String),
    #[error("Tools {0:?} changed during pin preparation")]
    ToolsChanged(String),
    #[error("the reviewed pack documents conflict with the requested pin moves for Tools {0:?}")]
    ReviewedPinsConflict(String),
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

impl From<ConfigClientError> for PinMigrationError {
    fn from(error: ConfigClientError) -> Self {
        Self::Read(error.into())
    }
}

impl TransactionFailure for PinMigrationError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Read(error) => error.config_client_error(),
            Self::Write(error) => error.config_client_error(),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(in crate::pack) struct PreparedPinMigration {
    coordinate: String,
    installation: PreviousInstallation,
    edits: Vec<PinEdit>,
}

#[derive(Clone, PartialEq, Eq)]
struct PreviousInstallation {
    doc_id: String,
    digest: String,
    plugins: Vec<InstalledPackPlugin>,
}

impl PreviousInstallation {
    async fn read(
        txn: &ConfigApplyTxn<'_>,
        owner: &str,
        coordinate: &str,
    ) -> Result<Self, PinMigrationError> {
        let record = read_record(txn, owner, coordinate).await?;
        let (Some(doc_id), Some(digest)) = (record.doc_id, record.digest) else {
            return Err(PinMigrationError::PreviousInstallationMissing);
        };
        Ok(Self {
            doc_id,
            digest,
            plugins: record.plugins,
        })
    }
}

#[derive(Clone)]
struct PinEdit {
    doc_id: String,
    before: Value,
    after: Tools,
    expected_pins: Vec<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
enum Pin {
    Unpinned,
    Previous,
    Different,
}

fn move_pin(named: bool, replacing: bool, pin: Pin) -> bool {
    named && replacing && pin == Pin::Previous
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

pub(super) async fn prepare(
    access: &ConfigAccess,
    owner: &str,
    root: &PackIdentity,
    named_tools: &[String],
) -> Result<Option<PreparedPinMigration>, PinMigrationError> {
    if named_tools.is_empty() {
        return Ok(None);
    }
    let mut names = named_tools.to_vec();
    names.sort();
    if let Some(duplicate) = names.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(PinMigrationError::Duplicate(duplicate[0].clone()));
    }
    access
        .transact_readonly("pack.pin_migration.prepare", |txn| {
            let names = &names;
            Box::pin(async move {
                let installation = PreviousInstallation::read(txn, owner, &root.coordinate).await?;
                let (namespace, _) = crate::pack::registry::split_pack_coordinate(&root.coordinate);
                let mut edits = Vec::with_capacity(names.len());
                for id in names {
                    let (doc_id, before) =
                        read_desired_state_record_in_txn(txn, Collection::Tools, owner, id)
                            .await?
                            .ok_or_else(|| PinMigrationError::ToolsMissing(id.clone()))?;
                    let mut after: Tools =
                        serde_json::from_value(before.clone()).map_err(|source| {
                            PinMigrationError::Decode {
                                id: id.clone(),
                                source,
                            }
                        })?;
                    let expected_pins =
                        update_tools(&mut after, namespace, &installation.plugins, &root.plugins);
                    if expected_pins.is_empty() {
                        return Err(PinMigrationError::MatchingPinMissing(id.clone()));
                    }
                    edits.push(PinEdit {
                        doc_id,
                        before,
                        after,
                        expected_pins,
                    });
                }
                Ok::<_, PinMigrationError>(Some(PreparedPinMigration {
                    coordinate: root.coordinate.clone(),
                    installation,
                    edits,
                }))
            })
        })
        .await
}

pub(super) async fn transact_publication<'a, T, E, F>(
    access: &'a ConfigAccess,
    operation: &'static str,
    migration: Option<&PreparedPinMigration>,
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

pub(super) async fn apply(
    migration: Option<&PreparedPinMigration>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    policy: &dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<(), PinMigrationError> {
    verify(migration, txn, owner).await?;
    publish(migration, txn, owner, policy).await
}

pub(super) async fn verify(
    migration: Option<&PreparedPinMigration>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
) -> Result<(), PinMigrationError> {
    let Some(migration) = migration else {
        return Ok(());
    };
    if PreviousInstallation::read(txn, owner, &migration.coordinate).await?
        != migration.installation
    {
        return Err(PinMigrationError::InstallationChanged);
    }
    for edit in &migration.edits {
        if edit.current(txn, owner).await? != edit.before {
            return Err(PinMigrationError::ToolsChanged(edit.after.tools_id.clone()));
        }
    }
    Ok(())
}

pub(super) async fn publish(
    migration: Option<&PreparedPinMigration>,
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    policy: &dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<(), PinMigrationError> {
    let Some(migration) = migration else {
        return Ok(());
    };
    for edit in &migration.edits {
        let current = edit.current(txn, owner).await?;
        if current == edit.before {
            write_tools_document_in_txn(txn, &edit.after, policy).await?;
        } else if !edit.contains_expected_pins(current)? {
            return Err(PinMigrationError::ReviewedPinsConflict(
                edit.after.tools_id.clone(),
            ));
        }
    }
    Ok(())
}

impl PinEdit {
    async fn current(
        &self,
        txn: &ConfigApplyTxn<'_>,
        owner: &str,
    ) -> Result<Value, PinMigrationError> {
        let id = &self.after.tools_id;
        read_desired_state_record_in_txn(txn, Collection::Tools, owner, id)
            .await?
            .filter(|(doc_id, _)| doc_id == &self.doc_id)
            .map(|(_, value)| value)
            .ok_or_else(|| PinMigrationError::ToolsChanged(id.clone()))
    }

    fn contains_expected_pins(&self, current: Value) -> Result<bool, PinMigrationError> {
        let tools: Tools =
            serde_json::from_value(current).map_err(|source| PinMigrationError::Decode {
                id: self.after.tools_id.clone(),
                source,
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
