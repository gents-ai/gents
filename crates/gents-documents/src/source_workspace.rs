//! Source workspaces: a header (`SourceWorkspace`), its files (`SourceFile`)
//! and what a Node attests about them (`SourceReceipt`). The field contracts
//! are Lean `SourceWorkspace` (`Proofs/Documents/SourceWorkspace.lean`); who
//! may write and read them is `Identity.SourceWorkspaceAccess`.

mod admission;
mod digest;
mod document;
mod query;
mod spec;
mod store;
#[cfg(all(test, feature = "embedded-node"))]
mod tests;
mod trust;

pub use admission::{
    admitted_tags, canonical_tags, collide, content_for_role, content_of, first_collision,
    path_admitted, role_of, tag_admitted, tree_checked, workspace_budgets_admitted, Budget,
    Content, FileFacts, Role, TreeCheck, MAX_BLOB_BYTES, MAX_CASES, MAX_CASE_BYTES, MAX_FILES,
    MAX_PATH_BYTES, MAX_PATH_SEGMENTS, MAX_TAGS, MAX_TAG_BYTES, MAX_TEXT_BYTES,
    MAX_WORKSPACE_BYTES,
};
pub use digest::{canonical_spec, digest_preimage, source_digest};
pub use document::{
    SourceFileDocument, SourceReceiptDocument, SourceWorkspaceDocument, SourceWorkspaceError,
};
pub use query::{
    find_workspace, list_workspaces, read_file_at, read_receipts, receipt_ids, update_workspace,
    StoredReceipt, StoredWorkspace, WorkspaceChange,
};
pub use spec::{
    LensBinding, LensMode, LensSpec, LensUse, PageSpec, PluginCase, PluginSpec, SourceKind,
    SourceSpec, ViewSpec, PLUGIN_SOURCE_NAMESPACE,
};
pub use store::{
    create_receipt, create_workspace, delete_digest_admitted, delete_file, delete_workspace,
    delete_workspace_checked, delete_workspace_checked_in_txn, files_admitted, grant_reader,
    put_file, read_tree, read_workspace, revoke_reader, spec_admitted, workspace_delete_digest,
    FileContent, NewWorkspace, SourceTree, StoredFile,
};
#[cfg(feature = "embedded-node")]
pub use trust::file_writer_current;
pub use trust::{
    attested_by_node, attested_receipts, observed_owner, owner_read, read_owner_as, receipt_owners,
    AttestedReceipts, OwnerRead, ReceiptOwners,
};
