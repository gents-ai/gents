use anyhow::{Context, Result};
use gents_protocol::document_query::{
    fields::pack_installation as fields, Direction, Filter, Query, Selection,
};
use gents_protocol::operations::pack::{InstalledPack, PackSource};
use gents_protocol::views::View;
use gents_store::config_client::ConfigAccess;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct InstalledPackRow {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub coordinate: Option<String>,
    pub version: Option<String>,
    pub digest: Option<String>,
    pub source: Option<PackSource>,
    pub plugin_store: Option<bool>,
}

pub struct InstalledPacks {
    owner: String,
    coordinate: Option<String>,
}

impl InstalledPacks {
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            coordinate: None,
        }
    }

    pub fn coordinate(mut self, coordinate: impl Into<String>) -> Self {
        self.coordinate = Some(coordinate.into());
        self
    }
}

impl View for InstalledPacks {
    type Collection = fields::Doc;
    type Row = InstalledPackRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        let query = Query::select(
            Selection::doc_id()
                .field(fields::COORDINATE)
                .field(fields::VERSION)
                .field(fields::DIGEST)
                .field(fields::SOURCE)
                .field(fields::PLUGIN_STORE),
        )
        .filter(Filter::eq(fields::NODE_DID, &self.owner));
        match &self.coordinate {
            Some(coordinate) => query
                .filter(Filter::eq(fields::COORDINATE, coordinate))
                .limit(2),
            None => query.order_by(fields::COORDINATE, Direction::Asc),
        }
    }
}

pub fn installed_pack_row(row: InstalledPackRow) -> Result<InstalledPack> {
    let required = |value: Option<String>, field: &str| {
        value.with_context(|| {
            format!(
                "installation record {} has a missing or malformed {field} field",
                row.doc_id
            )
        })
    };
    Ok(InstalledPack {
        coordinate: required(row.coordinate, "coordinate")?,
        version: required(row.version, "version")?,
        digest: required(row.digest, "digest")?,
        source: row.source,
    })
}

pub async fn list_installed_packs(
    access: &ConfigAccess,
    owner: &str,
) -> Result<Vec<InstalledPack>> {
    access
        .read_view(&InstalledPacks::new(owner))
        .await?
        .into_iter()
        .filter(|row| row.plugin_store != Some(true))
        .map(installed_pack_row)
        .collect()
}
