//! A workspace as one build reads it: the header and every file in one
//! read-only transaction, checked whole, with the digest the build attests.

use gents_documents::source_workspace::{
    file_writer_current, read_tree, Budget, SourceTree, SourceWorkspaceError, TreeCheck,
};
use gents_store::config_client::ConfigAccess;

use super::build::SourceBuildError;

#[derive(Debug, Clone, PartialEq)]
pub struct SourceSnapshot {
    pub workspace_doc_id: String,
    pub tree: SourceTree,
    pub source_digest: String,
}

/// Reads the workspace as `access` and refuses a tree that is not admitted
/// whole, exceeds a budget, has no digest, or holds a file whose writer no
/// longer updates the workspace as `node` reads it.
pub async fn snapshot(
    access: &ConfigAccess,
    node: &identity::Did,
    workspace_doc_id: &str,
) -> Result<SourceSnapshot, SourceBuildError> {
    let read = access
        .transact_readonly("source.snapshot", |txn| {
            Box::pin(async move {
                let Some(tree) = read_tree(txn, workspace_doc_id).await? else {
                    return Ok::<_, SourceWorkspaceError>(None);
                };
                let mut untrusted = None;
                for file in &tree.files {
                    if !file_writer_current(txn, node, workspace_doc_id, &file.doc_id).await? {
                        untrusted = Some(file.document.path.clone());
                        break;
                    }
                }
                Ok(Some((tree, untrusted)))
            })
        })
        .await?;
    let Some((tree, untrusted)) = read else {
        return Err(SourceBuildError::WorkspaceMissing {
            doc_id: workspace_doc_id.to_owned(),
        });
    };
    let check = tree.tree_check();
    if check != TreeCheck::Admitted {
        return Err(SourceBuildError::Tree { check });
    }
    let budget = tree.budget();
    if budget != Budget::Admitted {
        return Err(SourceBuildError::Budget { budget });
    }
    if let Some(path) = untrusted {
        return Err(SourceBuildError::UntrustedWriter { path });
    }
    let source_digest = tree.digest().ok_or(SourceBuildError::NoDigest)?;
    Ok(SourceSnapshot {
        workspace_doc_id: workspace_doc_id.to_owned(),
        tree,
        source_digest,
    })
}
