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
    let mut by_coordinate: BTreeMap<String, ReadablePackInstallation> = BTreeMap::new();
    for record in records {
        let coordinate = super::required_record_field_str(record, "coordinate")?;
        let version = super::required_record_field_str(record, "version")?;
        let digest = super::required_record_field_str(record, "digest")?;
        let plugin_store = super::is_plugin_store_row(record);
        let (namespace, _) = crate::pack::registry::split_pack_coordinate(coordinate);
        let installed_plugins: Vec<super::InstalledPackPlugin> =
            super::decode_record_field(record, "plugins", owner, coordinate)?;
        let plugins = installed_plugins
            .into_iter()
            .map(|plugin| format!("{namespace}/{}", plugin.name))
            .collect::<Vec<_>>();
        let public_record = serde_json::json!({
            "coordinate": coordinate,
            "version": version,
            "digest": digest,
            "plugin_store": plugin_store,
            "source": record["source"],
            "source_history": record["source_history"],
        });
        if let Some(existing) = by_coordinate.get_mut(coordinate) {
            for plugin in plugins {
                if !existing.plugins.contains(&plugin) {
                    existing.plugins.push(plugin);
                }
            }
        } else {
            by_coordinate.insert(
                coordinate.to_owned(),
                ReadablePackInstallation {
                    coordinate: coordinate.to_owned(),
                    version: version.to_owned(),
                    digest: digest.to_owned(),
                    plugin_store,
                    plugins,
                    record: public_record,
                },
            );
        }
    }
    Ok(by_coordinate.into_values().collect())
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
