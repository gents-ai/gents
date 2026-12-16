//! What the Node trusts of a source document beyond its policy: a receipt
//! only when its owner reads as this Node, a file only while its owner still
//! updates the workspace (Lean `Identity.SourceWorkspaceAccess`).

#[cfg(feature = "embedded-node")]
use gents_protocol::schemas::SOURCE_FILE_NAME;
use gents_protocol::schemas::SOURCE_RECEIPT_NAME;
#[cfg(feature = "embedded-node")]
use gents_protocol::schemas::SOURCE_WORKSPACE_NAME;
use gents_store::config_client::{ConfigApplyTxn, ConfigClientError};
use serde::{Deserialize, Serialize};

use super::document::SourceWorkspaceError;
use super::query::{read_receipts, receipt_ids, StoredReceipt};

/// What a read of a document's owner established. `Other` is an owner that
/// was read and is not the Node asked about; `Unknown` is a read that
/// answered nothing, which establishes neither another owner nor absence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerRead {
    ThisNode,
    Other,
    Unknown,
}

pub fn owner_read(observed: Option<&str>, node: &str) -> OwnerRead {
    match observed {
        None => OwnerRead::Unknown,
        Some(owner) if owner == node => OwnerRead::ThisNode,
        Some(_) => OwnerRead::Other,
    }
}

/// A receipt is the Node's attestation only when its owner was read and is
/// that Node.
pub fn attested_by_node(read: OwnerRead) -> bool {
    match read {
        OwnerRead::ThisNode => true,
        OwnerRead::Other | OwnerRead::Unknown => false,
    }
}

/// The owner the store answers `reader` for one document, on the
/// transaction's own snapshot and without replacing its actor or signer.
///
/// An embedded transaction answers the owner of a live document its reader
/// reads. A User-signed HTTP transaction is refused a reader that is not its
/// own principal, and learns of its principal only whether it owns the
/// document; both are an owner that was not read.
pub async fn observed_owner(
    txn: &ConfigApplyTxn<'_>,
    reader: &identity::Did,
    collection: &str,
    doc_id: &str,
) -> Result<Option<String>, SourceWorkspaceError> {
    match txn
        .document_owners_as(reader, collection, &[doc_id.to_owned()])
        .await
    {
        Ok(observations) => Ok(observations
            .into_iter()
            .find(|observation| observation.doc_id == doc_id && observation.visible)
            .and_then(|observation| observation.owner)
            .map(|owner| owner.as_str().to_owned())),
        Err(ConfigClientError::OwnerObservationRequiresEmbedded) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Whether `node` owns the document, as `reader` reads its owner.
pub async fn read_owner_as(
    txn: &ConfigApplyTxn<'_>,
    reader: &identity::Did,
    node: &identity::Did,
    collection: &str,
    doc_id: &str,
) -> Result<OwnerRead, SourceWorkspaceError> {
    Ok(owner_read(
        observed_owner(txn, reader, collection, doc_id)
            .await?
            .as_deref(),
        node.as_str(),
    ))
}

/// Whether the build trusts a file: its owner, read as the Node `node`,
/// holds `update` on the workspace now. An owner the read does not establish
/// is not trusted.
#[cfg(feature = "embedded-node")]
pub async fn file_writer_current(
    txn: &ConfigApplyTxn<'_>,
    node: &identity::Did,
    workspace_doc_id: &str,
    file_doc_id: &str,
) -> Result<bool, SourceWorkspaceError> {
    let Some(owner) = observed_owner(txn, node, SOURCE_FILE_NAME, file_doc_id).await? else {
        return Ok(false);
    };
    Ok(txn
        .actor_holds_document_permission(
            &identity::Did::new(owner)?,
            SOURCE_WORKSPACE_NAME,
            &[workspace_doc_id.to_owned()],
            defra_node::DocumentAccessMode::Named {
                permission: "update".into(),
                node_permission: acp::nac::NodePermission::DocumentUpdate,
            },
        )
        .await?)
}

/// A workspace's receipt rows as the Node reads them: the owner of every row
/// that is not the Node's, and the Node's own rows decoded, oldest first by
/// their sequence (Lean `SourceInstall.selectReceipt`).
#[derive(Debug, Clone, Default)]
pub struct AttestedReceipts {
    pub others: Vec<(String, OwnerRead)>,
    pub own: Vec<StoredReceipt>,
}

/// The owner of every receipt row naming a workspace, as the Node `node`
/// read it: the ids of the rows it owns and every other row with its owner.
/// External premise (defradb.rs document ACP): a document's owner is fixed when
/// it is created, so a transaction that cannot observe owners reads them
/// again from these, once it finds exactly these rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReceiptOwners {
    pub others: Vec<(String, OwnerRead)>,
    pub own: Vec<String>,
}

impl ReceiptOwners {
    /// Whether `doc_ids` are exactly the rows these owners were read for.
    pub fn read_for(&self, doc_ids: &[String]) -> bool {
        let mut read: Vec<&str> = self
            .others
            .iter()
            .map(|(doc_id, _)| doc_id.as_str())
            .chain(self.own.iter().map(String::as_str))
            .collect();
        let mut found: Vec<&str> = doc_ids.iter().map(String::as_str).collect();
        read.sort_unstable();
        found.sort_unstable();
        read == found
    }
}

/// Reads the owner of every receipt row naming the workspace (in `phase`
/// when one is given) as the Node `node`.
pub async fn receipt_owners(
    txn: &ConfigApplyTxn<'_>,
    node: &identity::Did,
    workspace_doc_id: &str,
    phase: Option<&str>,
) -> Result<ReceiptOwners, SourceWorkspaceError> {
    let mut owners = ReceiptOwners::default();
    for doc_id in receipt_ids(txn, workspace_doc_id, phase).await? {
        match read_owner_as(txn, node, node, SOURCE_RECEIPT_NAME, &doc_id).await? {
            OwnerRead::ThisNode => owners.own.push(doc_id),
            read => owners.others.push((doc_id, read)),
        }
    }
    Ok(owners)
}

/// Reads the owner of every receipt row naming the workspace (in `phase`
/// when one is given) as the Node `node`, then decodes only the rows it owns,
/// so another creator's row can neither hide nor reorder the Node's.
pub async fn attested_receipts(
    txn: &ConfigApplyTxn<'_>,
    node: &identity::Did,
    workspace_doc_id: &str,
    phase: Option<&str>,
) -> Result<AttestedReceipts, SourceWorkspaceError> {
    let owners = receipt_owners(txn, node, workspace_doc_id, phase).await?;
    Ok(AttestedReceipts {
        own: read_receipts(txn, &owners.own).await?,
        others: owners.others,
    })
}
