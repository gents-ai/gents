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

const REQUEST: &str = gents_protocol::schemas::AGENT_REQUEST_NAME;

/// Client preparation and runtime verification use the same compiled
/// AgentRequest schema, including for a queued edit or a Goal's first turn.
#[derive(Clone, Copy)]
pub struct RequestSigningSchema {
    ids: &'static HomePolicyIds,
    lineage: Option<SigningLineage>,
}

impl From<&'static HomePolicyIds> for RequestSigningSchema {
    fn from(ids: &'static HomePolicyIds) -> Self {
        Self { ids, lineage: None }
    }
}

impl RequestSigningSchema {
    pub(super) fn schema(self) -> Result<schema::CollectionVersion> {
        let mut schema = super::client_signed_agent::signing_schema(
            gents_protocol::schemas::AGENT_REQUEST,
            REQUEST,
            self.ids,
        )?;
        if let Some(pin) = self.lineage {
            pin.apply(&mut schema)?;
        }
        Ok(schema)
    }

    pub(super) async fn remote(endpoint: &GraphqlEndpoint) -> Result<Self> {
        let ids = endpoint.home_policy_ids().await?;
        let lineage = SigningLineage::resolve(endpoint, REQUEST, ids).await?;
        Ok(Self { ids, lineage })
    }

    #[cfg(feature = "embedded-node")]
    pub(super) fn local(node: &defra_node::Node) -> Result<Self> {
        let ids = crate::local::document_acp::node_policy_ids(node);
        if ids != HomePolicyIds::node_store() {
            return Ok(ids.into());
        }
        let Some(pin) = SigningLineage::approved(REQUEST) else {
            return Ok(ids.into());
        };
        let schema = node
            .get_collection(REQUEST)?
            .ok_or(ConfigClientError::ClientConfigurationUpdateInvalid)?;
        let lineage = pin.select(REQUEST, &serde_json::to_value([schema])?)?;
        Ok(Self { ids, lineage })
    }
}

impl ConfigAccess {
    pub async fn request_signing_schema(&self) -> Result<RequestSigningSchema> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => RequestSigningSchema::local(local.node()),
            Self::Graphql(endpoint) => RequestSigningSchema::remote(endpoint).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    enum ReleasePin {
        Fresh,
        Migrated,
        Unknown,
    }

    impl ReleasePin {
        fn value(self, fresh: &'static str, migrated: &'static str) -> &'static str {
            match self {
                Self::Fresh => fresh,
                Self::Migrated => migrated,
                Self::Unknown => "unregistered",
            }
        }
    }

    #[test]
    fn signing_uses_only_the_compiled_pair_for_the_requested_collection() {
        let name = "AgentRequest";
        let pin = SigningLineage::approved(name).unwrap();
        gents_lean_vocab::families::client_agent_creation_release_lineage::replay::<ReleasePin>(
            |i| {
                let row = json!({
                    "Name": if i.matches_name { name } else { "Page" },
                    "IsActive": i.active,
                    "VersionID": i.version.value(pin.fresh, pin.version),
                    "CollectionID": i.root.value(pin.fresh_root, pin.root)
                });
                let active = if i.singleton {
                    json!([row])
                } else {
                    json!([row, row])
                };
                match pin.select(name, &active) {
                    Ok(None) => ReleasePin::Fresh,
                    Ok(Some(_)) => ReleasePin::Migrated,
                    Err(_) => ReleasePin::Unknown,
                }
            },
        );
    }
}
