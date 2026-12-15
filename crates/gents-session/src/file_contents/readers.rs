use std::collections::BTreeSet;

use anyhow::{Context, Result};
use gents_protocol::schemas::{
    TOOL_FILE_CHANGE_NAME, TOOL_FILE_CONTENT_NAME, TOOL_FILE_INVENTORY_NAME,
};
use gents_protocol::session::{SessionReference, SessionScope};
use gents_store::config_client::ConfigApplyTxn;

/// The documents one retained capture consists of.
pub struct CaptureDocuments<'a> {
    pub observation: &'a str,
    pub inventory: &'a str,
    pub contents: BTreeSet<&'a str>,
}

/// Lean `FileInventory.FileImages.captureReaders`.
fn capture_readers(
    node_did: &str,
    owner_did: &str,
    requester_did: Option<&str>,
    started_by: Option<&SessionReference>,
    verified: bool,
) -> Vec<String> {
    let starter = started_by
        .filter(|source| verified && source.node_did == node_did)
        .and_then(|source| source.requester_did.as_deref());
    let mut readers = Vec::new();
    for reader in requester_did.into_iter().chain(starter) {
        if !reader.is_empty() && reader != owner_did && !readers.iter().any(|seen| seen == reader) {
            readers.push(reader.to_owned());
        }
    }
    readers
}

/// Lets the people behind the session `scope` read the capture its Agent,
/// this transaction's actor, has just retained there.
pub async fn grant_capture_readers(
    txn: &ConfigApplyTxn<'_>,
    scope: &SessionScope,
    documents: &CaptureDocuments<'_>,
) -> Result<()> {
    let owner = txn
        .actor_did()
        .context("a retained capture requires its owning Agent")?;
    let started_by = crate::session::origin::verified_recorded_starter(txn, scope)
        .await?
        .map(|link| SessionReference {
            node_did: link.scope.node_did,
            session_id: link.scope.session_id,
            requester_did: link.scope.requester_did,
        });
    let verified = started_by.is_some();
    for reader in capture_readers(
        &scope.node_did,
        owner,
        scope.requester_did.as_deref(),
        started_by.as_ref(),
        verified,
    ) {
        let reader = identity::Did::new(&reader)?;
        let contents = documents
            .contents
            .iter()
            .map(|document| (TOOL_FILE_CONTENT_NAME, *document));
        for (collection, document) in [
            (TOOL_FILE_CHANGE_NAME, documents.observation),
            (TOOL_FILE_INVENTORY_NAME, documents.inventory),
        ]
        .into_iter()
        .chain(contents)
        {
            txn.add_actor_relationship(collection, document, "reader", &reader)
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_readers_match_lean() {
        use gents_lean_vocab::families::file_inventory_contracts_capture_readers as family;
        family::replay(|input| {
            let started_by = input.started_by.as_ref().map(|source| SessionReference {
                node_did: source.node.clone(),
                session_id: source.session.clone(),
                requester_did: Some(source.requester.clone()),
            });
            capture_readers(
                &input.node,
                &input.owner,
                input.requester.as_deref(),
                started_by.as_ref(),
                input.verified,
            )
        });
    }
}
