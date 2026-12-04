use gents_protocol::document_query::journal;
use serde::{Deserialize, Deserializer};

use super::{ConfigAccess, ConfigApplyTxn, ConfigClientError};

#[derive(Debug, thiserror::Error)]
pub enum DocumentJournalError {
    #[error("reading document journal")]
    Read(#[from] ConfigClientError),
    #[error("invalid document journal response")]
    Response(#[from] serde_json::Error),
    #[error("invalid document update query")]
    Query(#[from] gents_protocol::graphql::GraphqlError),
}

/// DefraDB may advance `next` over positions whose entries the actor cannot read.
#[derive(Debug, Deserialize)]
pub struct DocumentJournalPage<T> {
    #[serde(deserialize_with = "position")]
    pub head: u64,
    #[serde(deserialize_with = "position")]
    pub next: u64,
    pub entries: Vec<T>,
}

#[derive(Debug, Deserialize)]
pub struct DocumentArrival {
    #[serde(deserialize_with = "position")]
    pub cursor: u64,
    #[serde(rename = "docID")]
    pub doc_id: String,
}

#[derive(Debug, Deserialize)]
pub struct DocumentUpdate {
    #[serde(flatten)]
    pub arrival: DocumentArrival,
    pub cid: String,
}

#[derive(Debug)]
pub struct DocumentUpdateVersion {
    pub document: serde_json::Value,
    pub changed_fields: Vec<String>,
}

#[derive(Deserialize)]
struct UpdateVersionData {
    historical: Vec<serde_json::Value>,
    change: Vec<UpdateCommit>,
}

#[derive(Deserialize)]
struct UpdateCommit {
    cid: String,
    links: Vec<UpdateLink>,
}

#[derive(Deserialize)]
struct UpdateLink {
    #[serde(rename = "fieldName")]
    field_name: String,
}

fn update_projection_ready(document_visible: bool, exact_commit: bool) -> bool {
    document_visible && exact_commit
}

impl ConfigAccess {
    pub async fn document_arrivals(
        &self,
        collection: &str,
        after: u64,
        limit: u16,
    ) -> Result<DocumentJournalPage<DocumentArrival>, DocumentJournalError> {
        decode(
            self.read(&journal::arrivals(collection, after, limit))
                .await?,
        )
    }

    pub async fn document_updates(
        &self,
        collection: &str,
        after: u64,
        limit: u16,
    ) -> Result<DocumentJournalPage<DocumentUpdate>, DocumentJournalError> {
        decode(
            self.read(&journal::updates(collection, after, limit))
                .await?,
        )
    }
}

impl ConfigApplyTxn<'_> {
    pub async fn document_arrivals(
        &self,
        collection: &str,
        after: u64,
        limit: u16,
    ) -> Result<DocumentJournalPage<DocumentArrival>, DocumentJournalError> {
        decode(
            self.run(&journal::arrivals(collection, after, limit))
                .await?,
        )
    }

    pub async fn document_updates(
        &self,
        collection: &str,
        after: u64,
        limit: u16,
    ) -> Result<DocumentJournalPage<DocumentUpdate>, DocumentJournalError> {
        decode(
            self.run(&journal::updates(collection, after, limit))
                .await?,
        )
    }

    pub async fn document_update_version(
        &self,
        collection: &str,
        update: &DocumentUpdate,
        fields: &[&str],
        filter: Option<&str>,
    ) -> Result<Option<DocumentUpdateVersion>, DocumentJournalError> {
        let doc_id = &update.arrival.doc_id;
        let filter = crate::graphql::selection_filter(filter, Some(("_docID", doc_id)))?;
        let query = journal::update_version(collection, doc_id, &update.cid, fields, &filter)?;
        let response = self.run(&query).await?;
        let envelope: Envelope<UpdateVersionData> = serde_json::from_value(response)?;
        let mut data = envelope.data;
        let document = data.historical.pop().filter(|doc| doc["_docID"] == *doc_id);
        let commit = data.change.pop().filter(|commit| commit.cid == update.cid);
        if !update_projection_ready(document.is_some(), commit.is_some())
            || !data.historical.is_empty()
            || !data.change.is_empty()
        {
            return Ok(None);
        }
        Ok(document
            .zip(commit)
            .map(|(document, commit)| DocumentUpdateVersion {
                document,
                changed_fields: commit
                    .links
                    .into_iter()
                    .map(|link| link.field_name)
                    .collect(),
            }))
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct Journal<T> {
    journal: DocumentJournalPage<T>,
}

fn decode<T>(response: serde_json::Value) -> Result<DocumentJournalPage<T>, DocumentJournalError>
where
    T: serde::de::DeserializeOwned,
{
    Ok(serde_json::from_value::<Envelope<Journal<T>>>(response)?
        .data
        .journal)
}

fn position<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests;
