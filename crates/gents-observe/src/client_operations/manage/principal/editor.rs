use anyhow::{ensure, Context, Result};
use gents_documents::{
    patch::{SelfConfigPatch, SelfConfigTarget},
    read_desired_state_record_in_txn,
};
use gents_inference::backends::rotation::{
    backend_pool_members, set_backend_rotation_in_txn, BackendRotation, RotationOutcome,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigEditorRevision {
    pub document_id: String,
    pub composite_cid: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConfigEditorDocument {
    pub revision: ConfigEditorRevision,
    /// Canonical editable fields encoded natively so integer settings retain precision.
    pub content: String,
}

pub fn revision_matches(
    expected: Option<&ConfigEditorRevision>,
    current: Option<&ConfigEditorRevision>,
) -> bool {
    matches!((expected, current), (Some(expected), Some(current)) if expected == current)
}

pub fn editable_fields(target: SelfConfigTarget) -> Vec<&'static str> {
    target
        .writable_fields()
        .into_iter()
        .filter(|field| !(target == SelfConfigTarget::InferenceBackend && *field == "auth"))
        .collect()
}

fn visible(target: SelfConfigTarget, value: &Value) -> Result<Map<String, Value>> {
    let object = value
        .as_object()
        .context("Configuration must be an object.")?;
    Ok(editable_fields(target)
        .into_iter()
        .filter_map(|field| {
            object
                .get(field)
                .map(|value| (field.to_owned(), value.clone()))
        })
        .collect())
}

pub async fn read_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    target: SelfConfigTarget,
    id: &str,
) -> Result<(ConfigEditorRevision, Value)> {
    let (document_id, value) =
        read_desired_state_record_in_txn(txn, target.collection(), node_did, id)
            .await?
            .context("This configuration no longer exists. Reopen Runtime Settings.")?;
    let composite = gents_store::graphql::newest_document_composite_commit_in_txn(
        txn,
        &document_id,
        "client.settings.read",
    )
    .await?
    .context("Configuration has no unambiguous composite revision.")?;
    Ok((
        ConfigEditorRevision {
            document_id,
            composite_cid: composite.cid,
        },
        value,
    ))
}

pub async fn read_config_editor_on(
    access: &ConfigAccess,
    node_did: &str,
    target: SelfConfigTarget,
    id: &str,
) -> Result<ConfigEditorDocument> {
    access
        .transact_readonly("client.settings.read", |txn| {
            Box::pin(async move {
                let (revision, value) = read_in_txn(txn, node_did, target, id).await?;
                Ok(ConfigEditorDocument {
                    revision,
                    content: serde_json::to_string_pretty(&visible(target, &value)?)?,
                })
            })
        })
        .await
}

const SETTINGS_CHANGED: &str = "Configuration changed since this editor opened. Reopen Runtime Settings and apply your edits to the current version.";
const ACCOUNTS_AUTH_CHANGED: &str =
    "Configuration changed since Accounts opened. Reopen Accounts before changing authentication.";
const ACCOUNTS_POOL_CHANGED: &str = "Configuration changed since Accounts opened. Reopen Accounts before changing the account pool.";

/// A revision-guarded save that loses a concurrent commit is the same stale
/// edit as one whose revision check failed. A dispatched client-signed write
/// is never replayed after a conflict, so over the User's HTTP endpoint the
/// loser sees the native conflict rather than a retried revision check.
fn stale_on_conflict<T>(result: Result<T>, message: &'static str) -> Result<T> {
    use gents_store::config_client::{ConfigClientError, TransactionFailure as _};
    result.map_err(|error| {
        if matches!(
            error.config_client_error(),
            Some(ConfigClientError::TransactionConflict(_))
        ) {
            error.context(message)
        } else {
            error
        }
    })
}

pub fn adopt_saved_projection(
    read_succeeded: bool,
    physical_matches: bool,
    content_matches: bool,
) -> bool {
    read_succeeded && physical_matches && content_matches
}

pub async fn read_backend_authentication_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
) -> Result<(ConfigEditorRevision, gents_documents::InferenceBackend)> {
    access
        .transact_readonly("client.backend.authentication.read", |txn| {
            Box::pin(async move {
                let (revision, value) =
                    read_in_txn(txn, node_did, SelfConfigTarget::InferenceBackend, id).await?;
                Ok((revision, serde_json::from_value(value)?))
            })
        })
        .await
}

/// The native credential control patches only authentication. It retains the
/// other canonical fields and rejects an edit against an unseen document version.
pub async fn save_backend_authentication_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
    expected: &ConfigEditorRevision,
    auth: &gents_documents::BackendAuth,
) -> Result<()> {
    let patch = vec![("auth".to_owned(), Some(serde_json::to_value(auth)?))];
    stale_on_conflict(
        access
            .transact_write("client.backend.authentication.save", |txn| {
                let patch = &patch;
                Box::pin(async move {
                    let (current, _) =
                        read_in_txn(txn, node_did, SelfConfigTarget::InferenceBackend, id).await?;
                    ensure!(
                        revision_matches(Some(expected), Some(&current)),
                        ACCOUNTS_AUTH_CHANGED
                    );
                    super::patch_config_components_in_txn(
                        txn,
                        node_did,
                        None,
                        &[(
                            SelfConfigTarget::InferenceBackend,
                            id.to_owned(),
                            patch.clone(),
                        )],
                    )
                    .await
                })
            })
            .await,
        ACCOUNTS_AUTH_CHANGED,
    )
}

/// Switches a subscription backend between one account and the account pool
/// through the shared operator write. A caller holding a revision gets the same
/// stale-edit refusal as the authentication control.
pub async fn set_backend_rotation_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
    expected: Option<&ConfigEditorRevision>,
    rotation: BackendRotation,
) -> Result<RotationOutcome> {
    let saved = access
        .transact_write("client.backend.rotation.save", |txn| {
            Box::pin(async move {
                if let Some(expected) = expected {
                    let (current, _) =
                        read_in_txn(txn, node_did, SelfConfigTarget::InferenceBackend, id).await?;
                    ensure!(
                        revision_matches(Some(expected), Some(&current)),
                        ACCOUNTS_POOL_CHANGED
                    );
                }
                set_backend_rotation_in_txn(txn, node_did, id, rotation).await
            })
        })
        .await;
    let backend = if expected.is_some() {
        stale_on_conflict(saved, ACCOUNTS_POOL_CHANGED)?
    } else {
        saved?
    };
    let members = backend_pool_members(access, &backend).await?;
    Ok(RotationOutcome { backend, members })
}

/// A committed save remains successful when its follow-up observation fails.
/// `None` requires reopening before another edit; a newer, unseen revision must
/// never become the baseline for the editor's existing buffer.
pub async fn save_config_editor_on(
    access: &ConfigAccess,
    node_did: &str,
    target: SelfConfigTarget,
    id: &str,
    expected: &ConfigEditorRevision,
    content: &str,
) -> Result<Option<ConfigEditorDocument>> {
    ensure!(
        content.len() <= 512 * 1024,
        "Configuration exceeds 512 KiB."
    );
    let proposed: Map<String, Value> =
        serde_json::from_str(content).context("Enter a JSON object for configuration.")?;
    let fields = editable_fields(target);
    ensure!(
        proposed.keys().all(|key| fields.contains(&key.as_str())),
        "Only editable configuration fields are allowed. Authentication belongs in Accounts."
    );
    let admission =
        super::observe_agent_patches(access, node_did, &[(target, id.to_owned(), Vec::new())])
            .await?;
    let approved = stale_on_conflict(
        access
            .transact_write("client.settings.save", |txn| {
                let proposed = &proposed;
                let fields = &fields;
                let admission = admission.as_ref();
                Box::pin(async move {
                    let (current, retained) = read_in_txn(txn, node_did, target, id).await?;
                    ensure!(
                        revision_matches(Some(expected), Some(&current)),
                        SETTINGS_CHANGED
                    );
                    let retained = visible(target, &retained)?;
                    let patch: SelfConfigPatch = fields
                        .iter()
                        .filter_map(|field| {
                            let candidate = proposed.get(*field);
                            (retained.get(*field) != candidate)
                                .then(|| ((*field).to_owned(), candidate.cloned()))
                        })
                        .collect();
                    super::patch_config_components_in_txn(
                        txn,
                        node_did,
                        admission,
                        &[(target, id.to_owned(), patch)],
                    )
                    .await?;
                    let (_, canonical) =
                        read_desired_state_record_in_txn(txn, target.collection(), node_did, id)
                            .await?
                            .context("Saved configuration disappeared in its transaction.")?;
                    visible(target, &canonical)
                })
            })
            .await,
        SETTINGS_CHANGED,
    )?;
    adopt_saved_editor(access, node_did, target, id, expected, &approved).await
}

async fn adopt_saved_editor(
    access: &ConfigAccess,
    node_did: &str,
    target: SelfConfigTarget,
    id: &str,
    expected: &ConfigEditorRevision,
    approved: &Map<String, Value>,
) -> Result<Option<ConfigEditorDocument>> {
    match read_config_editor_on(access, node_did, target, id).await {
        Ok(document) => {
            let content_matches = serde_json::from_str::<Map<String, Value>>(&document.content)
                .is_ok_and(|observed| &observed == approved);
            Ok(adopt_saved_projection(
                true,
                document.revision.document_id == expected.document_id,
                content_matches,
            )
            .then_some(document))
        }
        Err(_) => {
            tracing::warn!("Configuration saved; its updated editor projection is unavailable");
            Ok(None)
        }
    }
}
