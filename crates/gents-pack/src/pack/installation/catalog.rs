use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::pack::store::StoredName;
use gents_store::config_client::ConfigAccess;

/// A pack installed on a node and the stored artifact its installation names.
pub struct InstalledCatalogEntry {
    /// The installation record, as the pack catalog reports it.
    pub record: Value,
    pub has_documents: bool,
    pub stored: StoredName,
}

/// Caller-ACP-readable `PackInstallation` summary (including `plugin_store: true`
/// rows), read strictly through DefraDB ACP with ZERO unfiltered disk scan.
#[derive(Debug, Clone)]
pub struct ReadablePackInstallation {
    pub coordinate: String,
    pub version: String,
    pub digest: String,
    pub plugin_store: bool,
    pub plugins: Vec<String>,
    pub record: Value,
}

/// Read ONLY the `PackInstallation` rows visible to `access` on `owner` under
/// DefraDB ACP (never consulting host disk directories).
pub async fn readable_pack_installations(
    access: &ConfigAccess,
    owner: &str,
) -> Result<Vec<ReadablePackInstallation>> {
    use gents_protocol::document_query::{
        fields::pack_installation as fields, Direction, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::new()
            .field(fields::COORDINATE)
            .field(fields::VERSION)
            .field(fields::DIGEST)
            .field(fields::PLUGIN_STORE)
            .field(fields::PLUGINS)
            .field(fields::SOURCE)
            .field(fields::SOURCE_HISTORY),
    )
    .filter(Filter::eq(fields::NODE_DID, owner))
    .order_by(fields::COORDINATE, Direction::Asc)
    .render();
    let response = access.read(&rendered).await?;
    let records = response["data"]["PackInstallation"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("reading pack installation records"))?;
    let mut out = Vec::with_capacity(records.len());
    for record in records {
        let coordinate = super::required_record_field_str(record, "coordinate")?;
        let version = super::required_record_field_str(record, "version")?;
        let digest = super::required_record_field_str(record, "digest")?;
        let plugin_store = super::is_plugin_store_row(record);
        let plugins = record
            .get("plugins")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.as_str().map(str::to_owned).or_else(|| {
                            item.get("plugin")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let public_record = serde_json::json!({
            "coordinate": coordinate,
            "version": version,
            "digest": digest,
            "plugin_store": plugin_store,
            "source": record["source"],
            "source_history": record["source_history"],
        });
        out.push(ReadablePackInstallation {
            coordinate: coordinate.to_owned(),
            version: version.to_owned(),
            digest: digest.to_owned(),
            plugin_store,
            plugins,
            record: public_record,
        });
    }
    Ok(out)
}

/// The packs installed on `owner`, by coordinate. A document pack is read from
/// its `PackInstallation` record, never from the home's copy of it; other kinds
/// are read from `home`'s install records. A coordinate installed both ways is
/// refused.
pub async fn installed_catalog(
    access: &ConfigAccess,
    owner: &str,
    home: Option<&Path>,
) -> Result<BTreeMap<String, InstalledCatalogEntry>> {
    use gents_protocol::document_query::{
        fields::pack_installation as fields, Direction, Filter, Query, Selection,
    };
    let mut installed = BTreeMap::new();
    let rendered = Query::select(
        Selection::new()
            .field(fields::COORDINATE)
            .field(fields::VERSION)
            .field(fields::DIGEST)
            .field(fields::PLUGIN_STORE)
            .field(fields::SOURCE)
            .field(fields::SOURCE_HISTORY),
    )
    .filter(Filter::eq(fields::NODE_DID, owner))
    .order_by(fields::COORDINATE, Direction::Asc)
    .render();
    let response = access.read(&rendered).await?;
    let records = response["data"]["PackInstallation"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("reading pack installation records"))?;
    for record in records
        .iter()
        .filter(|row| !super::is_plugin_store_row(row))
    {
        let coordinate = super::required_record_field_str(record, "coordinate")?;
        let version = super::required_record_field_str(record, "version")?;
        let digest = super::required_record_field_str(record, "digest")?;
        let public_record = serde_json::json!({
            "coordinate": coordinate, "version": version, "digest": digest,
            "source": record["source"], "source_history": record["source_history"],
        });
        let entry = InstalledCatalogEntry {
            stored: StoredName {
                version: version.to_owned(),
                digest: digest.to_owned(),
            },
            record: public_record,
            has_documents: true,
        };
        installed.insert(coordinate.to_owned(), entry);
    }
    let Some(home) = home else {
        return Ok(installed);
    };
    for record in crate::pack::list_home_installs(home)? {
        if record.has_documents {
            continue;
        }
        anyhow::ensure!(
            !installed.contains_key(&record.coordinate),
            "pack {} has conflicting installed records",
            record.coordinate
        );
        let entry = InstalledCatalogEntry {
            stored: StoredName {
                version: record.version.clone(),
                digest: record.digest.clone(),
            },
            record: serde_json::to_value(&record)?,
            has_documents: false,
        };
        installed.insert(record.coordinate, entry);
    }
    Ok(installed)
}
