use super::load::VIEW_COLLECTIONS;
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigClientError, ConfigurationRows};
use rapidhash::RapidHashSet;
use serde_json::Value;

/// Removes every refused row of the view query and returns the document IDs of
/// the contained ones.
pub(super) async fn admit_view(
    admission: &mut ConfigurationRows<'_, '_>,
    data: &mut Value,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let mut contained = RapidHashSet::default();
    let collections = VIEW_COLLECTIONS
        .iter()
        .filter(|collection| **collection != Collection::Node)
        .map(|collection| collection.graphql_type())
        .chain([
            gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME,
            "CertifiedAssignmentState",
        ]);
    for collection in collections {
        contained.extend(admission.admit(collection, data).await?);
    }
    Ok(contained)
}
