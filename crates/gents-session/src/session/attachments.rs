//! The files a session holds (Lean `AttachmentStaging`).

use base64::{engine::general_purpose::STANDARD, Engine};
use gents_protocol::document_query::{
    fields::attachment as fields, rows, Filter, Query, Rendered, Selection,
};
use gents_protocol::request_input::{AttachmentFile, AttachmentKey, AttachmentReference};
use gents_protocol::schemas;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};
use rapidhash::RapidHashSet;

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum AttachmentStorageError {
    #[error("The file {name} is not stored in this session. Attach it again.")]
    NotStored { name: String },
    #[error("This session no longer holds the file {name}. Start a new session and attach the file there.")]
    Missing { name: String, digest: String },
    #[error("The stored copy of the file {name} does not match what was attached. Start a new session and attach the file there.")]
    Changed { name: String, digest: String },
    #[error("The files of this session could not be read or saved. Try again.")]
    Store(#[from] ConfigClientError),
}

/// Makes the session hold every file `references` name, in the transaction
/// that publishes them (`AttachmentStaging.decide`). The unique index fences
/// two senders of one file: the aborted one is rebuilt and finds it held, so
/// the caller's transaction must be one that rebuilds.
pub async fn stage_attachments_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    references: &[AttachmentReference],
    files: &[AttachmentFile],
) -> Result<(), AttachmentStorageError> {
    let mut staged = RapidHashSet::default();
    for reference in references {
        let key = reference.key();
        if !staged.insert(key.clone()) {
            continue;
        }
        let held = stored(session_doc_id, &key, Selection::new().field(fields::SIZE));
        let held = txn.run(&held).await?;
        match (
            rows(&held, schemas::ATTACHMENT_NAME).first(),
            files.iter().find(|file| file.reference().key() == key),
        ) {
            (Some(row), _) if row["size"] == key.size => {}
            (Some(_), _) => {
                return Err(AttachmentStorageError::Changed {
                    name: reference.name.clone(),
                    digest: key.digest,
                })
            }
            (None, Some(file)) => create(txn, session_doc_id, &key, file.data()).await?,
            (None, None) => {
                return Err(AttachmentStorageError::NotStored {
                    name: reference.name.clone(),
                })
            }
        }
    }
    Ok(())
}

async fn create(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    key: &AttachmentKey,
    data: &str,
) -> Result<(), ConfigClientError> {
    let created = txn
        .execute_client_signed_create(
            "mutation($input: AttachmentMutationInputArg!) { create_Attachment(input: $input) { _docID } }",
            &serde_json::json!({"input": {
                "_filed_underID": session_doc_id,
                "session_doc_id": session_doc_id,
                "digest": key.digest,
                "size": key.size,
                "data": data,
            }}),
            schemas::ATTACHMENT,
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, schemas::ATTACHMENT_NAME)?;
    txn.add_resource_relationship(
        schemas::ATTACHMENT_NAME,
        &doc_id,
        "parent",
        schemas::SESSION_POLICY_RESOURCE,
        session_doc_id,
    )
    .await
}

/// Copies one file the session `from` holds into the session `to`, which does
/// not hold it yet.
pub(super) async fn copy_attachment_in_txn(
    txn: &ConfigApplyTxn<'_>,
    from: &str,
    to: &str,
    key: &AttachmentKey,
    name: &str,
) -> Result<(), AttachmentStorageError> {
    let data = read_attachment_in_txn(txn, from, key, name).await?;
    Ok(create(txn, to, key, &data).await?)
}

/// The base64 of one file the session holds. `name` is what its message calls
/// it.
pub async fn read_attachment(
    access: &ConfigAccess,
    session_doc_id: &str,
    key: &AttachmentKey,
    name: &str,
) -> Result<String, AttachmentStorageError> {
    let query = stored(session_doc_id, key, Selection::new().field(fields::DATA));
    let response = access
        .execute_with_variables(&query.document, &query.variables)
        .await?;
    verified(&response, key, name)
}

/// [`read_attachment`] inside the caller's transaction.
pub async fn read_attachment_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    key: &AttachmentKey,
    name: &str,
) -> Result<String, AttachmentStorageError> {
    let query = stored(session_doc_id, key, Selection::new().field(fields::DATA));
    verified(&txn.run(&query).await?, key, name)
}

fn stored(
    session_doc_id: &str,
    key: &AttachmentKey,
    selection: Selection<fields::Doc>,
) -> Rendered {
    Query::select(selection)
        .filter(
            Filter::eq(fields::FILED_UNDER_ID, session_doc_id)
                .and(Filter::eq(fields::DIGEST, key.digest.as_str())),
        )
        .limit(1)
        .render()
}

/// `AttachmentStaging.readOutcome`: only bytes that have the key's size and
/// digest are returned.
///
/// External premise: DefraDB omits from its response a collection the actor
/// may not read at all (`{"data":{}}`), which is a caller who reads no file.
fn verified(
    response: &serde_json::Value,
    key: &AttachmentKey,
    name: &str,
) -> Result<String, AttachmentStorageError> {
    let (name, digest) = (|| name.to_owned(), || key.digest.clone());
    let row = rows(response, schemas::ATTACHMENT_NAME)
        .first()
        .ok_or_else(|| AttachmentStorageError::Missing {
            name: name(),
            digest: digest(),
        })?;
    row["data"]
        .as_str()
        .filter(|data| {
            STANDARD
                .decode(data)
                .is_ok_and(|bytes| AttachmentKey::of(&bytes) == *key)
        })
        .map(str::to_owned)
        .ok_or_else(|| AttachmentStorageError::Changed {
            name: name(),
            digest: digest(),
        })
}
