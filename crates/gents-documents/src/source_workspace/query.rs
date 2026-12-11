//! Reads of source documents by name, kind, tag and workspace, and the
//! header's own update. A header update changes neither which files the
//! workspace has nor who reads it, so it leaves `membership_rev` as read.

use chrono::{DateTime, SecondsFormat, Utc};
use gents_protocol::document_query::{
    fields::source_file, fields::source_receipt, fields::source_workspace, Direction, Filter,
    Query, Rendered, Selection,
};
use gents_protocol::graphql::graphql_rows_from_response;
use gents_protocol::schemas::{
    SOURCE_FILE_NAME, SOURCE_RECEIPT_NAME, SOURCE_WORKSPACE, SOURCE_WORKSPACE_NAME,
};
use gents_store::config_client::{ConfigApplyTxn, ConfigRead};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::admission::admitted_tags;
use super::document::{
    SourceFileDocument, SourceReceiptDocument, SourceWorkspaceDocument, SourceWorkspaceError,
};
use super::spec::SourceKind;
use super::store::{spec_admitted, update, StoredFile};

type Result<T> = std::result::Result<T, SourceWorkspaceError>;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StoredWorkspace {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    #[serde(flatten)]
    pub document: SourceWorkspaceDocument,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StoredReceipt {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    #[serde(flatten)]
    pub document: SourceReceiptDocument,
}

/// `rendered` run as a read in `reader`'s transaction.
pub(super) async fn read_rendered(reader: &dyn ConfigRead, rendered: &Rendered) -> Result<Value> {
    Ok(reader
        .execute_read_with_variables(&rendered.document, &rendered.variables)
        .await?)
}

fn decoded<T>(response: &Value, collection: &str) -> Result<Vec<T>>
where
    T: serde::de::DeserializeOwned,
{
    graphql_rows_from_response(response, collection)
        .into_iter()
        .map(|row| Ok(serde_json::from_value(row)?))
        .collect()
}

/// The workspaces of `node_did` of `kind` that carry every one of `tags`,
/// newest change first. No tag asks for no tag filter.
pub async fn list_workspaces(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    kind: Option<SourceKind>,
    tags: &[String],
) -> Result<Vec<StoredWorkspace>> {
    let mut filters = vec![Filter::eq(source_workspace::NODE_DID, node_did)];
    if let Some(kind) = kind {
        filters.push(Filter::eq(source_workspace::KIND, kind.as_str()));
    }
    for tag in tags {
        filters.push(Filter::contains(source_workspace::TAGS, tag.as_str()));
    }
    let rendered = Query::select(Selection::all().field(source_workspace::DOC_ID))
        .filter(Filter::all(filters))
        .order_by(source_workspace::UPDATED_AT, Direction::Desc)
        .render();
    decoded(&txn.run(&rendered).await?, SOURCE_WORKSPACE_NAME)
}

/// The workspace `node_did` names `workspace_id`, by its whole unique key.
pub async fn find_workspace(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    workspace_id: &str,
) -> Result<Option<StoredWorkspace>> {
    let rendered = Query::select(Selection::all().field(source_workspace::DOC_ID))
        .filter(Filter::all([
            Filter::eq(source_workspace::NODE_DID, node_did),
            Filter::eq(source_workspace::WORKSPACE_ID, workspace_id),
        ]))
        .render();
    Ok(decoded(&txn.run(&rendered).await?, SOURCE_WORKSPACE_NAME)?.pop())
}

/// The file of a workspace at `path`.
pub async fn read_file_at(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    path: &str,
) -> Result<Option<StoredFile>> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "_docID")]
        doc_id: String,
        #[serde(flatten)]
        document: SourceFileDocument,
    }
    let rendered = Query::select(Selection::all().field(source_file::DOC_ID))
        .filter(Filter::all([
            Filter::eq(source_file::WORKSPACE_ID, workspace_doc_id),
            Filter::eq(source_file::PATH, path),
        ]))
        .render();
    Ok(
        decoded::<Row>(&txn.run(&rendered).await?, SOURCE_FILE_NAME)?
            .pop()
            .map(|row| StoredFile {
                doc_id: row.doc_id,
                document: row.document,
            }),
    )
}

/// The document ids of the receipt rows that name the workspace, in `phase`
/// when one is given, whoever wrote them. Nothing else of a row is read: its
/// fields are decoded only once its owner is known.
pub async fn receipt_ids(
    txn: &dyn ConfigRead,
    workspace_doc_id: &str,
    phase: Option<&str>,
) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "_docID")]
        doc_id: String,
    }
    let mut filter = Filter::eq(source_receipt::WORKSPACE_ID, workspace_doc_id);
    if let Some(phase) = phase {
        filter = filter.and(Filter::eq(source_receipt::PHASE, phase));
    }
    let rendered = Query::select(Selection::doc_id()).filter(filter).render();
    Ok(
        decoded::<Row>(&read_rendered(txn, &rendered).await?, SOURCE_RECEIPT_NAME)?
            .into_iter()
            .map(|row| row.doc_id)
            .collect(),
    )
}

/// The receipts `doc_ids` names, oldest first by the sequence each records.
pub async fn read_receipts(txn: &dyn ConfigRead, doc_ids: &[String]) -> Result<Vec<StoredReceipt>> {
    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rendered = Query::select(Selection::all().field(source_receipt::DOC_ID))
        .filter(Filter::any_of(
            source_receipt::DOC_ID,
            doc_ids.iter().cloned(),
        ))
        .render();
    let mut receipts: Vec<StoredReceipt> =
        decoded(&read_rendered(txn, &rendered).await?, SOURCE_RECEIPT_NAME)?;
    receipts.sort_by(|left, right| {
        (left.document.sequence, &left.doc_id).cmp(&(right.document.sequence, &right.doc_id))
    });
    Ok(receipts)
}

/// The header fields an update may write. `None` leaves a field as stored;
/// `Some(None)` clears an optional one.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceChange<'a> {
    pub display_name: Option<Option<&'a str>>,
    pub description: Option<Option<&'a str>>,
    pub spec: Option<&'a Value>,
    pub tags: Option<&'a [String]>,
}

pub async fn update_workspace(
    txn: &ConfigApplyTxn<'_>,
    workspace_doc_id: &str,
    kind: SourceKind,
    change: &WorkspaceChange<'_>,
    now: DateTime<Utc>,
) -> Result<()> {
    let mut input = Map::new();
    if let Some(display_name) = change.display_name {
        input.insert("display_name".into(), display_name.into());
    }
    if let Some(description) = change.description {
        input.insert("description".into(), description.into());
    }
    if let Some(spec) = change.spec {
        spec_admitted(kind, spec)?;
        input.insert("spec".into(), spec.clone());
    }
    if let Some(tags) = change.tags {
        let tags = admitted_tags(tags).ok_or(SourceWorkspaceError::Tags)?;
        input.insert(
            "tags".into(),
            if tags.is_empty() {
                Value::Null
            } else {
                tags.into()
            },
        );
    }
    input.insert(
        "updated_at".into(),
        now.to_rfc3339_opts(SecondsFormat::Millis, true).into(),
    );
    update(
        txn,
        SOURCE_WORKSPACE_NAME,
        SOURCE_WORKSPACE,
        workspace_doc_id,
        Value::Object(input),
    )
    .await
}
