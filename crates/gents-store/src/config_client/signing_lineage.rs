//! Select only between compiled release identities. The endpoint supplies
//! neither the fields to sign nor an arbitrary replacement version.
use super::{ConfigAccess, ConfigClientError, GraphqlEndpoint, Result};
use crate::schema::catalog::rc8;
use gents_protocol::schemas::HomePolicyIds;
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) struct SigningLineage {
    fresh: &'static str,
    fresh_root: &'static str,
    version: &'static str,
    root: &'static str,
}

impl SigningLineage {
    fn approved(name: &str) -> Option<Self> {
        let entry = crate::schema::catalog::baseline(HomePolicyIds::node_store())
            .iter()
            .find(|entry| entry.name == name)?;
        let fresh = entry.expected_version?;
        let (version, root) = rc8::UPGRADES
            .iter()
            .find(|step| step.name == name && step.fresh == fresh)
            .map(|step| (step.successor, step.root))
            .or_else(|| rc8::retained(name, fresh))?;
        Some(Self {
            fresh,
            fresh_root: entry.expected_collection_id?,
            version,
            root,
        })
    }

    fn select(self, name: &str, active: &Value) -> Result<Option<Self>> {
        let invalid = ConfigClientError::ClientConfigurationUpdateInvalid;
        let Some([row]) = active.as_array().map(Vec::as_slice) else {
            return Err(invalid);
        };
        if row["Name"] != name || row["IsActive"] != true {
            return Err(invalid);
        }
        if row["VersionID"] == self.version && row["CollectionID"] == self.root {
            return Ok(Some(self));
        }
        if row["VersionID"] == self.fresh && row["CollectionID"] == self.fresh_root {
            return Ok(None);
        }
        Err(invalid)
    }

    pub(super) async fn resolve(
        endpoint: &GraphqlEndpoint,
        name: &str,
        ids: &HomePolicyIds,
    ) -> Result<Option<Self>> {
        if ids != HomePolicyIds::node_store() {
            return Ok(None);
        }
        let Some(pin) = Self::approved(name) else {
            return Ok(None);
        };
        let active = ConfigAccess::Graphql(endpoint.clone())
            .schema_request(
                net::http::Method::GET,
                &format!("collections?name={name}"),
                None,
            )
            .await?;
        pin.select(name, &active)
    }

    pub(super) fn apply(self, schema: &mut schema::CollectionVersion) -> Result<()> {
        if schema.version_id != self.fresh || schema.collection_id != self.fresh_root {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        }
        schema.version_id = self.version.to_owned();
        schema.collection_id = self.root.to_owned();
        Ok(())
    }
}
