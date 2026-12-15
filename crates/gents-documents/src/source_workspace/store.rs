//! The writers and whole-tree reader of a source workspace. Every change of
//! which files a workspace has or who reads it writes the header in the same
//! transaction, so two of them share a write and are ordered; an edit of an
//! existing file writes that file alone (Lean
//! `SourceWorkspace.membership_changes_of_one_workspace_are_ordered`,
//! `a_delete_misses_no_reader_change`,
//! `an_edit_follows_membership_and_orders_none`).

use chrono::{DateTime, SecondsFormat, Utc};
use gents_protocol::document_query::{
    fields::source_file, fields::source_workspace, Filter, Query, Selection,
};
use gents_protocol::file_changes::blob_hex;
use gents_protocol::graphql::graphql_rows_from_response;
use gents_protocol::schemas::{
    SOURCE_FILE, SOURCE_FILE_NAME, SOURCE_RECEIPT, SOURCE_RECEIPT_NAME, SOURCE_WORKSPACE,
    SOURCE_WORKSPACE_NAME,
};
use gents_store::config_client::{
    publish_node_managers_in_txn, ConfigAccess, ConfigApplyTxn, ConfigClientError, ConfigRead,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::admission::{
    admitted_tags, path_admitted, tree_checked, workspace_budgets_admitted, Budget, Content,
    FileFacts, TreeCheck, MAX_FILES, MAX_WORKSPACE_BYTES,
};
use super::digest::{canonical_spec, digest_preimage, source_digest};
use super::document::{
    SourceFileDocument, SourceReceiptDocument, SourceWorkspaceDocument, SourceWorkspaceError,
};
use super::query::read_rendered;
use super::spec::{SourceKind, SourceSpec};

type Result<T> = std::result::Result<T, SourceWorkspaceError>;

const NODE_RESOURCE: &str = "nodes";
const WORKSPACE_RESOURCE: &str = "source_workspaces";

fn stamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) async fn create(
    txn: &ConfigApplyTxn<'_>,
    collection: &'static str,
    schema: &'static str,
    input: Value,
) -> Result<String> {
    let response = txn
        .execute_client_signed_create(
            &format!(
                "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
            ),
            &json!({ "input": input }),
            schema,
        )
        .await?;
    Ok(gents_store::graphql::created_doc_id(&response, collection)
        .map_err(ConfigClientError::from)?)
}

pub(super) async fn update(
    txn: &ConfigApplyTxn<'_>,
    collection: &'static str,
    schema: &'static str,
    doc_id: &str,
    input: Value,
) -> Result<()> {
    let response = txn
        .execute_client_signed_update(
            &format!(
                r#"mutation($input: {collection}MutationInputArg!) {{ update_{collection}(filter: {{_docID: {{_eq: "{}"}}}}, input: $input) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(doc_id)
            ),
            &json!({ "input": input }),
            schema,
        )
        .await?;
    let changed =
        gents_store::graphql::mutation_documents(&response, &format!("update_{collection}"))
            .map_err(ConfigClientError::from)?
            .map_or(0, <[Value]>::len);
    if changed == 1 {
        Ok(())
    } else {
        Err(SourceWorkspaceError::NotApplied {
            collection,
            doc_id: doc_id.to_owned(),
        })
    }
}

/// Whether `spec` is a canonical spec of a workspace of `kind`.
pub fn spec_admitted(kind: SourceKind, spec: &Value) -> Result<()> {
    SourceSpec::decode(kind, spec).map_err(|source| SourceWorkspaceError::Spec { kind, source })?;
    canonical_spec(spec).ok_or(SourceWorkspaceError::SpecNotCanonical)?;
    Ok(())
}

/// Whether files written together are admitted before any transaction reads
/// the workspace: each path and each content alone, then the set as one tree
/// and one budget. The workspace's other files are checked as each is put.
pub fn files_admitted(files: &[(&str, FileContent<'_>)]) -> Result<()> {
    for (path, content) in files {
        if !path_admitted(path) {
            return Err(SourceWorkspaceError::Path {
                path: (*path).to_owned(),
            });
        }
        let budget = workspace_budgets_admitted(std::slice::from_ref(&content.facts(path)));
        if budget != Budget::Admitted {
            return Err(SourceWorkspaceError::File {
                path: (*path).to_owned(),
                budget,
            });
        }
    }
    let paths: Vec<&str> = files.iter().map(|(path, _)| *path).collect();
    let check = tree_checked(&paths);
    if check != TreeCheck::Admitted {
        return Err(SourceWorkspaceError::Tree { check });
    }
    let facts: Vec<FileFacts> = files
        .iter()
        .map(|(path, content)| content.facts(path))
        .collect();
    let budget = workspace_budgets_admitted(&facts);
    if budget != Budget::Admitted {
        return Err(SourceWorkspaceError::Budget { budget });
    }
    Ok(())
}

pub struct NewWorkspace<'a> {
    pub workspace_id: &'a str,
    pub node_did: &'a str,
    pub kind: SourceKind,
    pub display_name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub spec: &'a Value,
    pub tags: &'a [String],
}

/// Creates the header, its `parent` relationship to the Node document
/// `node_doc_id` and that Node's owner and administrators as managers of its
/// readers, in the caller's transaction. The creator owns the workspace, so
/// initial files may be written in the same transaction via [`put_file`].
pub async fn create_workspace(
    txn: &ConfigApplyTxn<'_>,
    node_doc_id: &str,
    new: &NewWorkspace<'_>,
    now: DateTime<Utc>,
) -> Result<String> {
    spec_admitted(new.kind, new.spec)?;
    let tags = admitted_tags(new.tags).ok_or(SourceWorkspaceError::Tags)?;
    let mut input = Map::new();
    input.insert("workspace_id".into(), new.workspace_id.into());
    input.insert("node_did".into(), new.node_did.into());
    input.insert("kind".into(), new.kind.as_str().into());
    if let Some(display_name) = new.display_name {
        input.insert("display_name".into(), display_name.into());
    }
    if let Some(description) = new.description {
        input.insert("description".into(), description.into());
    }
    input.insert("spec".into(), new.spec.clone());
    if !tags.is_empty() {
        input.insert("tags".into(), tags.into());
    }
    input.insert("membership_rev".into(), 0.into());
    input.insert("file_count".into(), 0.into());
    input.insert("created_at".into(), stamp(now).into());
    input.insert("updated_at".into(), stamp(now).into());
    let doc_id = create(
        txn,
        SOURCE_WORKSPACE_NAME,
        SOURCE_WORKSPACE,
        Value::Object(input),
    )
    .await?;
    txn.add_resource_relationship(
        SOURCE_WORKSPACE_NAME,
        &doc_id,
        "parent",
        NODE_RESOURCE,
        node_doc_id,
    )
    .await?;
    publish_node_managers_in_txn(
        txn,
        SOURCE_WORKSPACE_NAME,
        &doc_id,
        "reader_manager",
        node_doc_id,
    )
    .await?;
    Ok(doc_id)
}

pub async fn read_workspace(
    txn: &dyn ConfigRead,
    workspace_doc_id: &str,
) -> Result<Option<SourceWorkspaceDocument>> {
    let rendered = Query::<source_workspace::Doc>::select(Selection::all())
        .doc_id(workspace_doc_id)
        .render();
    let response = read_rendered(txn, &rendered).await?;
    graphql_rows_from_response(&response, SOURCE_WORKSPACE_NAME)
        .into_iter()
        .next()
        .map(|row| Ok(serde_json::from_value(row)?))
        .transpose()
}

/// A file as a whole-tree read found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub doc_id: String,
    pub document: SourceFileDocument,
}

/// One row of a workspace's file index as the store returned it (Lean
/// `SourceWorkspace.IndexRow`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct IndexRow {
    #[serde(rename = "_docID")]
    pub(super) doc_id: Option<String>,
    pub(super) path: Option<String>,
}

/// The files a snapshot found, or none when a row lacks its document id or
/// its path.
pub(super) fn indexed_files(rows: &[IndexRow]) -> Option<Vec<(String, String)>> {
    rows.iter()
        .map(|row| Some((row.doc_id.clone()?, row.path.clone()?)))
        .collect()
}

/// The documents the workspace's delete removes: every row by its document
/// id, whatever its path.
pub(super) fn deletable_files(rows: &[IndexRow]) -> Vec<String> {
    rows.iter().filter_map(|row| row.doc_id.clone()).collect()
}

async fn index_rows(txn: &dyn ConfigRead, workspace_doc_id: &str) -> Result<Vec<IndexRow>> {
    let rendered = Query::select(Selection::doc_id().field(source_file::PATH))
        .filter(Filter::eq(source_file::WORKSPACE_ID, workspace_doc_id))
        .render();
    let response = read_rendered(txn, &rendered).await?;
    graphql_rows_from_response(&response, SOURCE_FILE_NAME)
        .into_iter()
        .map(|row| Ok(serde_json::from_value(row)?))
        .collect()
}

async fn file_index(txn: &dyn ConfigRead, workspace_doc_id: &str) -> Result<Vec<(String, String)>> {
    indexed_files(&index_rows(txn, workspace_doc_id).await?).ok_or(SourceWorkspaceError::FileIndex)
}

/// The file at `path`, found by its whole unique key, so the read is of that
/// file alone and an edit of another file is not ordered against it.
async fn file_at(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    path: &str,
) -> Result<Option<String>> {
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::all([
            Filter::eq(source_file::WORKSPACE_ID, workspace_doc_id),
            Filter::eq(source_file::PATH, path),
        ]))
        .render();
    let response = txn.run(&rendered).await?;
    Ok(deletable_files(
        &graphql_rows_from_response(&response, SOURCE_FILE_NAME)
            .into_iter()
            .map(serde_json::from_value)
            .collect::<std::result::Result<Vec<IndexRow>, _>>()?,
    )
    .pop())
}

async fn live_workspace(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
) -> Result<SourceWorkspaceDocument> {
    read_workspace(txn, workspace_doc_id).await?.ok_or_else(|| {
        SourceWorkspaceError::WorkspaceMissing {
            doc_id: workspace_doc_id.to_owned(),
        }
    })
}

async fn read_file(txn: &dyn ConfigRead, doc_id: &str) -> Result<Option<SourceFileDocument>> {
    let rendered = Query::<source_file::Doc>::select(Selection::all())
        .doc_id(doc_id)
        .render();
    let response = read_rendered(txn, &rendered).await?;
    graphql_rows_from_response(&response, SOURCE_FILE_NAME)
        .into_iter()
        .next()
        .map(|row| Ok(serde_json::from_value(row)?))
        .transpose()
}

async fn membership_changed(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    header: &SourceWorkspaceDocument,
    file_count: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    update(
        txn,
        SOURCE_WORKSPACE_NAME,
        SOURCE_WORKSPACE,
        workspace_doc_id,
        json!({
            "membership_rev": header.membership_rev + 1,
            "file_count": file_count,
            "updated_at": stamp(now),
        }),
    )
    .await
}

#[derive(Debug, Clone, Copy)]
pub enum FileContent<'a> {
    Text(&'a str),
    Blob(&'a [u8]),
}

impl FileContent<'_> {
    fn facts(&self, path: &str) -> FileFacts {
        let (content, bytes) = match self {
            Self::Text(text) => (Content::Text, text.len()),
            Self::Blob(bytes) => (Content::Blob, bytes.len()),
        };
        FileFacts {
            path: path.to_owned(),
            content,
            bytes: bytes as u64,
        }
    }

    fn field(&self) -> (&'static str, Value) {
        match self {
            Self::Text(text) => ("text", Value::from(*text)),
            Self::Blob(bytes) => ("blob", Value::from(blob_hex(bytes))),
        }
    }
}

/// Puts one file and returns its document. A new path is checked with the
/// header's count and the tree against the header and file index this
/// transaction read, and written with the header; an existing file's content
/// is replaced and the header is left as it was read.
pub async fn put_file(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    path: &str,
    content: FileContent<'_>,
    now: DateTime<Utc>,
) -> Result<String> {
    files_admitted(&[(path, content)])?;
    let header = live_workspace(txn, workspace_doc_id).await?;
    let (field, value) = content.field();
    if let Some(doc_id) = file_at(txn, workspace_doc_id, path).await? {
        update(
            txn,
            SOURCE_FILE_NAME,
            SOURCE_FILE,
            &doc_id,
            json!({ field: value }),
        )
        .await?;
        return Ok(doc_id);
    }
    let index = file_index(txn, workspace_doc_id).await?;
    if header.file_count >= MAX_FILES as u64 {
        return Err(SourceWorkspaceError::Tree {
            check: TreeCheck::TooManyFiles,
        });
    }
    let mut paths: Vec<&str> = index.iter().map(|(_, path)| path.as_str()).collect();
    paths.push(path);
    let check = tree_checked(&paths);
    if check != TreeCheck::Admitted {
        return Err(SourceWorkspaceError::Tree { check });
    }
    let doc_id = create(
        txn,
        SOURCE_FILE_NAME,
        SOURCE_FILE,
        json!({
            "_workspaceID": workspace_doc_id,
            "path": path,
            "created_at": stamp(now),
            field: value,
        }),
    )
    .await?;
    membership_changed(txn, workspace_doc_id, &header, header.file_count + 1, now).await?;
    Ok(doc_id)
}

pub async fn delete_file(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    path: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let header = live_workspace(txn, workspace_doc_id).await?;
    let doc_id = file_at(txn, workspace_doc_id, path).await?.ok_or_else(|| {
        SourceWorkspaceError::FileMissing {
            path: path.to_owned(),
        }
    })?;
    txn.delete_document_with_schema(SOURCE_FILE_NAME, &doc_id, SOURCE_FILE)
        .await?;
    membership_changed(
        txn,
        workspace_doc_id,
        &header,
        header.file_count.saturating_sub(1),
        now,
    )
    .await
}

/// The header write every grant and withdrawal of a `reader` makes, which
/// orders it against the workspace's delete: a relationship is no document,
/// so nothing else of the change is validated at a commit.
async fn readers_changed(txn: &ConfigApplyTxn<'_>, workspace_doc_id: &str) -> Result<()> {
    let header = live_workspace(txn, workspace_doc_id).await?;
    update(
        txn,
        SOURCE_WORKSPACE_NAME,
        SOURCE_WORKSPACE,
        workspace_doc_id,
        json!({ "membership_rev": header.membership_rev + 1 }),
    )
    .await
}

pub async fn grant_reader(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    reader: &identity::Did,
) -> Result<()> {
    readers_changed(txn, workspace_doc_id).await?;
    Ok(txn
        .add_actor_relationship(SOURCE_WORKSPACE_NAME, workspace_doc_id, "reader", reader)
        .await?)
}

pub async fn revoke_reader(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    reader: &identity::Did,
) -> Result<()> {
    readers_changed(txn, workspace_doc_id).await?;
    Ok(txn
        .delete_actor_relationship(SOURCE_WORKSPACE_NAME, workspace_doc_id, "reader", reader)
        .await?)
}

/// Whether `expected_digest` authorizes deleting a workspace whose current
/// content-bound delete digest is `current_digest` (Lean
/// `Identity.SourceWorkspaceAccess.deleteDigestAdmitted`).
pub fn delete_digest_admitted(expected_digest: &str, current_digest: &str) -> bool {
    !expected_digest.is_empty() && expected_digest == current_digest
}

fn canonical_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(left, _)| *left);
            let mut sorted = serde_json::Map::with_capacity(entries.len());
            for (key, item) in entries {
                sorted.insert(key.clone(), canonical_json_value(item));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json_value).collect()),
        _ => value.clone(),
    }
}

/// The content-bound digest of a workspace's header and every file as stored,
/// for delete confirmation. Always hashes every raw file's path and content
/// fields (never an `Option` digest) and canonicalizes `spec` object keys
/// recursively, so any edit to any file or header field invalidates a prior
/// preview while key ordering in `spec` stays stable.
pub fn workspace_delete_digest(workspace_doc_id: &str, tree: &SourceTree) -> String {
    let mut files: Vec<&StoredFile> = tree.files.iter().collect();
    files.sort_by(|left, right| {
        (left.document.path.as_str(), left.doc_id.as_str())
            .cmp(&(right.document.path.as_str(), right.doc_id.as_str()))
    });
    let file_rows: Vec<Value> = files
        .into_iter()
        .map(|file| {
            json!([
                file.doc_id,
                file.document.path,
                file.document
                    .text
                    .as_deref()
                    .map(|text| gents_protocol::file_changes::content_hash(text.as_bytes())),
                file.document
                    .blob
                    .as_deref()
                    .map(|blob| gents_protocol::file_changes::content_hash(blob.as_bytes())),
            ])
        })
        .collect();
    let payload = json!({
        "doc_id": workspace_doc_id,
        "workspace_id": tree.header.workspace_id,
        "kind": tree.header.kind.as_str(),
        "spec": canonical_json_value(&tree.header.spec),
        "display_name": tree.header.display_name,
        "description": tree.header.description,
        "tags": tree.header.tags,
        "membership_rev": tree.header.membership_rev,
        "file_count": tree.header.file_count,
        "updated_at": tree.header.updated_at,
        "files": file_rows,
    });
    gents_protocol::file_changes::content_hash(payload.to_string().as_bytes())
}

/// Deletes the workspace as its owner or as the owner or an administrator of
/// its Node: one transaction writes the header, withdraws every `reader` and
/// deletes the header and every file it finds.
///
/// A local delete keeps the workspace's ACP object, and a reader left on it
/// would go on reading the workspace's receipts (Lean
/// `a_bare_delete_leaves_readers_reading`). A reader granted while the delete
/// runs wrote the header this transaction read, so the delete runs again and
/// lists that reader too.
pub async fn delete_workspace(
    access: &ConfigAccess,
    workspace_doc_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    access
        .transact_signed_conflict_rebuild("source_workspace.delete", |txn| {
            Box::pin(async move { delete_in(access, txn, workspace_doc_id, now).await })
        })
        .await
}

/// Re-checks [`workspace_delete_digest`] via [`delete_digest_admitted`] and
/// deletes the workspace inside the caller's transaction, returning the
/// deleted tree's source digest.
pub async fn delete_workspace_checked_in_txn(
    access: &ConfigAccess,
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    expected_digest: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let Some(tree) = read_tree(txn, workspace_doc_id).await? else {
        return Err(SourceWorkspaceError::WorkspaceMissing {
            doc_id: workspace_doc_id.to_owned(),
        });
    };
    let actual = workspace_delete_digest(workspace_doc_id, &tree);
    if !delete_digest_admitted(expected_digest, &actual) {
        return Err(SourceWorkspaceError::DeleteDigestMismatch {
            expected: expected_digest.to_owned(),
            actual,
        });
    }
    let digest = tree.digest();
    delete_in(access, txn, workspace_doc_id, now).await?;
    Ok(digest)
}

/// Like [`delete_workspace`], re-checking [`workspace_delete_digest`] inside
/// the delete transaction and returning the deleted tree's source digest.
pub async fn delete_workspace_checked(
    access: &ConfigAccess,
    workspace_doc_id: &str,
    expected_digest: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    access
        .transact_signed_conflict_rebuild("source_workspace.delete", |txn| {
            Box::pin(async move {
                delete_workspace_checked_in_txn(access, txn, workspace_doc_id, expected_digest, now)
                    .await
            })
        })
        .await
}

/// One attempt of [`delete_workspace`]. The readers are listed by `access`
/// outside the transaction's snapshot, after the header read that a
/// concurrent grant's write voids.
pub(super) async fn delete_in(
    access: &ConfigAccess,
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let header = live_workspace(txn, workspace_doc_id).await?;
    membership_changed(txn, workspace_doc_id, &header, 0, now).await?;
    let relationships = access
        .list_document_relationships(SOURCE_WORKSPACE_NAME, workspace_doc_id)
        .await?;
    for relationship in relationships {
        if relationship.relation == "reader" {
            let reader = identity::Did::new(relationship.subject)?;
            txn.delete_actor_relationship(
                SOURCE_WORKSPACE_NAME,
                workspace_doc_id,
                "reader",
                &reader,
            )
            .await?;
        }
    }
    for doc_id in deletable_files(&index_rows(txn, workspace_doc_id).await?) {
        txn.delete_document_with_schema(SOURCE_FILE_NAME, &doc_id, SOURCE_FILE)
            .await?;
    }
    txn.delete_document_with_schema(SOURCE_WORKSPACE_NAME, workspace_doc_id, SOURCE_WORKSPACE)
        .await?;
    Ok(())
}

/// Writes a receipt as the Node, under the Node document it names. The ACP
/// `workspace` relationship, through which the workspace's readers read the
/// receipt, is written only while the workspace exists; `_workspaceID` names
/// the workspace always.
pub async fn create_receipt(
    txn: &ConfigApplyTxn<'_>,
    receipt: &SourceReceiptDocument,
) -> Result<String> {
    let mut input = serde_json::to_value(receipt)?;
    if let Some(fields) = input.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    let doc_id = create(txn, SOURCE_RECEIPT_NAME, SOURCE_RECEIPT, input).await?;
    if read_workspace(txn, &receipt.workspace_doc_id)
        .await?
        .is_some()
    {
        txn.add_resource_relationship(
            SOURCE_RECEIPT_NAME,
            &doc_id,
            "workspace",
            WORKSPACE_RESOURCE,
            &receipt.workspace_doc_id,
        )
        .await?;
    }
    Ok(doc_id)
}

/// A workspace as one transaction read it whole: the files found by the
/// `_workspaceID` index, then the header and each file by document id. A
/// tree is read only within the file and byte budgets.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTree {
    pub header: SourceWorkspaceDocument,
    pub files: Vec<StoredFile>,
}

impl SourceTree {
    pub fn tree_check(&self) -> TreeCheck {
        let paths: Vec<&str> = self
            .files
            .iter()
            .map(|file| file.document.path.as_str())
            .collect();
        tree_checked(&paths)
    }

    pub fn budget(&self) -> Budget {
        let facts: Vec<FileFacts> = self
            .files
            .iter()
            .map(|file| file.document.facts())
            .collect();
        workspace_budgets_admitted(&facts)
    }

    fn hashes(&self) -> Option<Vec<(&str, String)>> {
        self.files
            .iter()
            .map(|file| Some((file.document.path.as_str(), file.document.hash()?)))
            .collect()
    }

    /// The bytes the digest is the SHA-256 of, over the header and files as
    /// stored. A spec without a canonical form has none, and neither has a
    /// file without bytes.
    pub fn digest_preimage(&self) -> Option<String> {
        let hashes = self.hashes()?;
        digest_preimage(
            self.header.kind,
            &self.header.spec,
            hashes.iter().map(|(path, hash)| (*path, hash.as_str())),
        )
    }

    pub fn digest(&self) -> Option<String> {
        let hashes = self.hashes()?;
        source_digest(
            self.header.kind,
            &self.header.spec,
            hashes.iter().map(|(path, hash)| (*path, hash.as_str())),
        )
    }
}

/// Reads the tree in `txn`'s transaction, as its actor reads it: a store
/// transaction, or the schema change a fence of that tree publishes in.
pub async fn read_tree(txn: &dyn ConfigRead, workspace_doc_id: &str) -> Result<Option<SourceTree>> {
    let index = file_index(txn, workspace_doc_id).await?;
    let Some(header) = read_workspace(txn, workspace_doc_id).await? else {
        return Ok(None);
    };
    if index.len() > MAX_FILES {
        return Err(SourceWorkspaceError::Tree {
            check: TreeCheck::TooManyFiles,
        });
    }
    let mut files = Vec::with_capacity(index.len());
    let mut bytes = 0u64;
    for (doc_id, path) in index {
        let document = read_file(txn, &doc_id)
            .await?
            .ok_or(SourceWorkspaceError::FileMissing { path })?;
        bytes = bytes.saturating_add(document.facts().bytes);
        if bytes > MAX_WORKSPACE_BYTES {
            return Err(SourceWorkspaceError::Budget {
                budget: Budget::WorkspaceTooLarge,
            });
        }
        files.push(StoredFile { doc_id, document });
    }
    Ok(Some(SourceTree { header, files }))
}
